//! 本地答题卡批改的纯逻辑（移植自 Electron 版渲染层）。
//!
//! 对应 TS 源：
//! - `src/renderer/gray-stats.ts` + `src/shared/blank-paper.ts`（灰度统计 / 空白卷判定）
//! - `src/renderer/sheet/omr.ts`（客观题填涂识别）
//! - `src/renderer/sheet/keypad.ts`（教师小键盘批改流状态机）
//! - `src/renderer/sheet/crop.ts`（归一化坐标 / 像素坐标 / 命中判定）
//! - `src/renderer/sheet/annotate.ts`（红笔批注图元生成 + 绘制几何）
//! - `src/renderer/panels/SheetPanel.tsx`（小题计分与整卷汇总的数据流）
//!
//! 这里不依赖 egui、不碰文件系统、不联网。
//! 批注的 `draw_stamp_ops` 只产出「画什么」（线段 / 圆 / 矩形 / 文字），
//! 真正画到屏幕上的 Canvas/egui 代码留给 UI 层。
//!
//! 数据结构通过 serde camelCase 序列化，字段形状与 `src/shared/sheet-types.ts` 对齐，
//! 方便与 Electron 版导出 / 交换 JSON。

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/* =====================================================================
 * 一、归一化坐标与裁剪几何（sheet/crop.ts）
 * ===================================================================== */

/// 归一化矩形：x、y、width、height 均在 [0, 1]，模板定义与原图尺寸无关。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 整型像素矩形（`toPixelRect` 的输出，可直接喂给 `ctx.getImageData` / `image::crop_imm`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// `Math.max(min, Math.min(max, val))` 的等价实现；NaN 继续传播为 NaN。
pub fn clamp(val: f64, min: f64, max: f64) -> f64 {
    if val.is_nan() {
        return f64::NAN;
    }
    val.min(max).max(min)
}

/// JS `Number(x.toFixed(digits))` 的近似实现。
///
/// 只用于展示/契约用的十进制四舍五入；与 JS `toFixed` 在二进制恰好落在
/// 半个 ULP 上的极端值可能有差异，正常像素统计与分值不会碰到。
fn round_to_fixed(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round() / factor
}

/// JS `Math.round` 对非负数等价于 `floor(x + 0.5)`。
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// 规范化矩形：先 clamp 到 [0, 1]，再给宽高兜底至少 0.001，结果保留 4 位小数。
///
/// 与 TS 版一致：负宽高先被 `clamp(..., 0, 1 - x)` 截成 0，再抬到 0.001，
/// 不会像早期注释暗示的那样翻转坐标（那个 `if width < 0` 分支在 TS 里是死代码）。
pub fn sanitize_normalized_rect(rect: NormalizedRect) -> NormalizedRect {
    let mut x = clamp(rect.x, 0.0, 1.0);
    let mut y = clamp(rect.y, 0.0, 1.0);
    let mut width = clamp(rect.width, 0.0, 1.0 - x);
    let mut height = clamp(rect.height, 0.0, 1.0 - y);

    if width < 0.0 {
        x += width;
        width = width.abs();
    }
    if height < 0.0 {
        y += height;
        height = height.abs();
    }

    NormalizedRect {
        x: round_to_fixed(x, 4),
        y: round_to_fixed(y, 4),
        width: round_to_fixed(width.max(0.001), 4),
        height: round_to_fixed(height.max(0.001), 4),
    }
}

/// 将归一化矩形映射到实际容器像素矩形；宽高至少 1 像素。
pub fn to_pixel_rect(
    rect: NormalizedRect,
    container_width: f64,
    container_height: f64,
) -> PixelRect {
    let norm = sanitize_normalized_rect(rect);
    PixelRect {
        x: js_round(norm.x * container_width) as u32,
        y: js_round(norm.y * container_height) as u32,
        width: js_round(norm.width * container_width).max(1.0) as u32,
        height: js_round(norm.height * container_height).max(1.0) as u32,
    }
}

/// 判断归一化坐标点 (px, py) 是否落在矩形内（四条边都算命中，闭区间）。
pub fn is_point_in_rect(px: f64, py: f64, rect: NormalizedRect) -> bool {
    px >= rect.x
        && px <= rect.x + rect.width
        && py >= rect.y
        && py <= rect.y + rect.height
}

/* =====================================================================
 * 二、灰度统计与空白卷判定（gray-stats.ts / blank-paper.ts）
 * ===================================================================== */

/// 采样目标：约 5 万个像素足以稳定估计标准差，比全采样快两个数量级。
pub const GRAY_TARGET_SAMPLES: usize = 50_000;

/// 空白卷判定的标准差上限（0..255 灰度尺度）。
///
/// 与 TS 版相同的**未标定经验值**：只拦几乎纯色的图，不确定时放行。
pub const BLANK_STDDEV_MAX: f64 = 6.0;

/// 图片灰度统计（由 `stats_from_image_data` 产出，供 `classify_blank_paper` 判定）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrayStats {
    /// 0..255 平均灰度
    pub mean: f64,
    /// 灰度标准差（0 = 完全均匀）
    pub std_dev: f64,
    /// 参与统计的采样像素数，必须 > 0
    pub samples: usize,
}

/// 空白卷三态判定：`blank` 跳过识别；`usable` 放行；`unknown` 统计缺失时不猜，放行。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlankVerdict {
    Blank,
    Usable,
    Unknown,
}

/// 判定一张图片是否「没有内容」。
///
/// 三条纪律与 TS 版一致：
/// - 统计缺失 / 非有限值 / 采样数为 0 → `Unknown`（不猜）；
/// - 严格小于阈值才判 `Blank`（恰好压在 6.0 上按有内容处理）；
/// - 只拦几乎纯色的图，宁可放行交给后续识别与复核。
pub fn classify_blank_paper(stats: Option<&GrayStats>) -> BlankVerdict {
    let Some(stats) = stats else {
        return BlankVerdict::Unknown;
    };
    if !stats.mean.is_finite() || !stats.std_dev.is_finite() || stats.samples == 0 {
        return BlankVerdict::Unknown;
    }
    if stats.std_dev < BLANK_STDDEV_MAX {
        BlankVerdict::Blank
    } else {
        BlankVerdict::Usable
    }
}

/// 采样步长：默认让样本数不超过 `GRAY_TARGET_SAMPLES`，显式 `Some(0)` 按 1 处理。
fn gray_sample_step(total_pixels: usize, step: Option<usize>) -> usize {
    match step {
        Some(s) if s > 0 => s,
        Some(_) => 1,
        None => (total_pixels / GRAY_TARGET_SAMPLES).max(1),
    }
}

fn finish_gray_stats(sum: f64, sum_sq: f64, n: usize) -> Option<GrayStats> {
    if n == 0 {
        return None;
    }
    let nf = n as f64;
    let mean = sum / nf;
    // 单遍方差公式；浮点误差可能给出极小负数，clamp 到 0
    let variance = (sum_sq / nf - mean * mean).max(0.0);
    let std_dev = variance.sqrt();
    if !mean.is_finite() || !std_dev.is_finite() {
        return None;
    }
    Some(GrayStats {
        mean,
        std_dev,
        samples: n,
    })
}

/// 从 RGBA 字节数组（长度按 4 对齐，多余尾部忽略）算灰度统计。
///
/// 灰度用 BT.601 加权：`0.299 r + 0.587 g + 0.114 b`（人眼对绿色最敏感，
/// 空白判定阈值按感知灰度定）。固定步长抽样，保证同一输入永远同一结果。
///
/// 输入不足一个像素返回 `None`；不修改入参。
pub fn stats_from_image_data(pixels: &[u8], step: Option<usize>) -> Option<GrayStats> {
    if pixels.len() < 4 {
        return None;
    }
    let total_pixels = pixels.len() / 4;
    if total_pixels == 0 {
        return None;
    }
    let step = gray_sample_step(total_pixels, step);

    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    let mut n = 0usize;
    let mut i = 0usize;
    while i < total_pixels {
        let o = i * 4;
        let gray = 0.299 * pixels[o] as f64
            + 0.587 * pixels[o + 1] as f64
            + 0.114 * pixels[o + 2] as f64;
        sum += gray;
        sum_sq += gray * gray;
        n += 1;
        i += step;
    }
    finish_gray_stats(sum, sum_sq, n)
}

/// 浮点通道版本，供非 u8 数据源（或单测里注入 NaN 的防御分支）使用。
///
/// 入参按 RGBA 四通道排列；任一采样值非有限都会让统计量变成 NaN 并返回 `None`，
/// 避免把非法统计量交给空白判定。
pub fn stats_from_rgba_f64(pixels: &[f64], step: Option<usize>) -> Option<GrayStats> {
    if pixels.len() < 4 {
        return None;
    }
    let total_pixels = pixels.len() / 4;
    if total_pixels == 0 {
        return None;
    }
    let step = gray_sample_step(total_pixels, step);

    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    let mut n = 0usize;
    let mut i = 0usize;
    while i < total_pixels {
        let o = i * 4;
        let gray = 0.299 * pixels[o] + 0.587 * pixels[o + 1] + 0.114 * pixels[o + 2];
        sum += gray;
        sum_sq += gray * gray;
        n += 1;
        i += step;
    }
    finish_gray_stats(sum, sum_sq, n)
}

/// 将 RGBA 像素数组提取为灰度矩阵（OMR 的直接输入），BT.601 加权后四舍五入到 u8。
///
/// 缺失的字节按 255（白）处理，与 TS 版 `data[idx] ?? 255` 的兜底一致。
pub fn image_data_to_grayscale_matrix(
    rgba: &[u8],
    width: usize,
    height: usize,
) -> Vec<Vec<u8>> {
    let mut matrix = Vec::with_capacity(height);
    for y in 0..height {
        let mut row = Vec::with_capacity(width);
        let row_offset = y * width * 4;
        for x in 0..width {
            let idx = row_offset + x * 4;
            let r = rgba.get(idx).copied().unwrap_or(255) as f64;
            let g = rgba.get(idx + 1).copied().unwrap_or(255) as f64;
            let b = rgba.get(idx + 2).copied().unwrap_or(255) as f64;
            row.push(js_round(0.299 * r + 0.587 * g + 0.114 * b) as u8);
        }
        matrix.push(row);
    }
    matrix
}

/* =====================================================================
 * 三、客观题填涂识别 OMR（sheet/omr.ts）
 * ===================================================================== */

/// 默认选项标签 A..H。
pub const DEFAULT_OMR_LABELS: [&str; 8] = ["A", "B", "C", "D", "E", "F", "G", "H"];

/// OMR 引擎参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OmrEngineOptions {
    /// 选项数量，默认 4（A/B/C/D）
    pub option_count: usize,
    /// 判定为填涂的最小黑像素比例（0..1），默认 0.18
    pub fill_ratio_threshold: f64,
    /// 深色像素二值化阈值（0..255），默认 150；灰度严格小于它才算深色
    pub darkness_threshold: f64,
    /// 选项标签列表；缺省时按默认 A..H 截取 option_count 个
    pub option_labels: Option<Vec<String>>,
    /// 是否允许多选；false 时只取最高项或在双涂时退回多字母
    pub allow_multiple: bool,
}

impl Default for OmrEngineOptions {
    fn default() -> Self {
        Self {
            option_count: 4,
            fill_ratio_threshold: 0.18,
            darkness_threshold: 150.0,
            option_labels: None,
            allow_multiple: false,
        }
    }
}

/// 单个选项的识别明细。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OmrOptionDetail {
    pub option: String,
    /// 综合有效密度（`fillRatio * (1 - avgGray/255)`），保留 3 位小数
    pub fill_ratio: f64,
    pub is_filled: bool,
}

/// 一道客观题的填涂识别结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OmrResult {
    pub question_no: String,
    /// 识别出的答案字符串，如 "B"、"AC" 或 ""（未作答）
    pub recognized_answer: String,
    pub options: Vec<OmrOptionDetail>,
    /// 判定置信度 0..1
    pub confidence: f64,
    pub is_blank: bool,
}

fn empty_omr_result(confidence: f64) -> OmrResult {
    OmrResult {
        question_no: String::new(),
        recognized_answer: String::new(),
        options: Vec::new(),
        confidence,
        is_blank: true,
    }
}

/// 从灰度矩阵识别一道客观题的填涂。
///
/// 算法与 TS 版逐步一致：
/// 1. 将题区按宽度均分成 `option_count` 个槽位，每槽横向内缩 10%，
///    纵向取 10%..90%，排除边框干扰；
/// 2. 统计每槽深色像素（`val < darkness_threshold`）占比与平均灰度；
///    `is_filled = fill_ratio >= fill_ratio_threshold && avg_gray < darkness_threshold`；
/// 3. 无填涂 → 空白（confidence 0.95）；
/// 4. 单选模式多涂：按（已四舍五入的）`fill_ratio` 降序排，若最高项
///    `> 1.3 * 次高项` 则只取最高项（confidence 以 0.5 归一）；否则沿用排序后
///    的填充项拼接（TS 版在排序后落入兜底分支，因此双涂会得到如 "AB" 的结果）。
///    多选模式保持原始选项顺序拼接。
///
/// 已知盲区（与 TS 仿真测试一致）：淡铅笔（灰 170）因平均灰度不满足
/// `< 150` 会被判为空白；等深双涂单选会返回两位字母。这两点由测试钉住，
/// 下游若需要「可疑卷」应结合 confidence / 复核队列处理。
pub fn detect_bubble_marks(
    grayscale_matrix: &[Vec<u8>],
    opts: &OmrEngineOptions,
) -> OmrResult {
    let option_count = opts.option_count;
    let fill_ratio_threshold = opts.fill_ratio_threshold;
    let darkness_threshold = opts.darkness_threshold;
    let allow_multiple = opts.allow_multiple;

    let height = grayscale_matrix.len();
    if height == 0 {
        return empty_omr_result(0.0);
    }
    let width = grayscale_matrix[0].len();
    if width == 0 {
        return empty_omr_result(0.0);
    }

    let labels: Vec<String> = match &opts.option_labels {
        Some(list) => list.clone(),
        None => DEFAULT_OMR_LABELS
            .iter()
            .take(option_count)
            .map(|s| s.to_string())
            .collect(),
    };

    let slot_width = width as f64 / option_count as f64;
    let start_y = (height as f64 * 0.1).floor() as isize;
    let end_y = (height as f64 * 0.9).floor() as isize;
    let y_lo = start_y.max(0) as usize;
    let y_hi = (end_y.max(0) as usize).min(height);

    let mut option_details: Vec<OmrOptionDetail> = Vec::with_capacity(option_count);

    for i in 0..option_count {
        let label = labels.get(i).cloned().unwrap_or_else(|| {
            char::from_u32(65u32.saturating_add(i as u32))
                .unwrap_or('?')
                .to_string()
        });

        let start_x = (i as f64 * slot_width + slot_width * 0.1).floor() as isize;
        let end_x = ((i + 1) as f64 * slot_width - slot_width * 0.1).floor() as isize;

        let mut total_pixels = 0usize;
        let mut dark_pixels = 0usize;
        let mut sum_gray = 0.0f64;

        if start_x < end_x && y_lo < y_hi {
            let x_lo = start_x.max(0) as usize;
            for y in y_lo..y_hi {
                let row = &grayscale_matrix[y];
                let x_hi = (end_x.max(0) as usize).min(row.len());
                for x in x_lo..x_hi {
                    let val = row[x] as f64;
                    total_pixels += 1;
                    sum_gray += val;
                    if val < darkness_threshold {
                        dark_pixels += 1;
                    }
                }
            }
        }

        let fill_ratio = if total_pixels > 0 {
            dark_pixels as f64 / total_pixels as f64
        } else {
            0.0
        };
        let avg_gray = if total_pixels > 0 {
            sum_gray / total_pixels as f64
        } else {
            255.0
        };
        // 综合加权密度：越黑、黑像素越多，score 越高
        let effective_density = fill_ratio * (1.0 - avg_gray / 255.0);
        let is_filled = fill_ratio >= fill_ratio_threshold && avg_gray < darkness_threshold;

        option_details.push(OmrOptionDetail {
            option: label,
            fill_ratio: round_to_fixed(effective_density, 3),
            is_filled,
        });
    }

    // 填涂项在 option_details 里的下标；sort 只作用于这个下标列表，
    // 不会改动 options 的原始顺序（等价于 TS 里 filter 出来的新数组）。
    let mut filled: Vec<usize> = option_details
        .iter()
        .enumerate()
        .filter(|(_, o)| o.is_filled)
        .map(|(i, _)| i)
        .collect();

    if filled.is_empty() {
        return OmrResult {
            question_no: String::new(),
            recognized_answer: String::new(),
            options: option_details,
            confidence: 0.95, // 确定未填涂
            is_blank: true,
        };
    }

    if !allow_multiple && filled.len() > 1 {
        // 单选模式下多个标记：按有效墨深降序（稳定排序，等值保持原选项顺序）
        filled.sort_by(|&a, &b| {
            option_details[b]
                .fill_ratio
                .partial_cmp(&option_details[a].fill_ratio)
                .unwrap_or(Ordering::Equal)
        });
        let top = &option_details[filled[0]];
        let second = &option_details[filled[1]];
        // 最高项显著高于次高项（> 1.3 倍）才裁定为单选最高项
        if top.fill_ratio > second.fill_ratio * 1.3 {
            let confidence = round_to_fixed((top.fill_ratio / 0.5).min(1.0), 2);
            return OmrResult {
                question_no: String::new(),
                recognized_answer: top.option.clone(),
                options: option_details,
                confidence,
                is_blank: false,
            };
        }
    }

    let recognized_answer: String = filled
        .iter()
        .map(|&i| option_details[i].option.as_str())
        .collect();
    let max_ratio = filled
        .iter()
        .map(|&i| option_details[i].fill_ratio)
        .fold(0.0f64, f64::max);

    OmrResult {
        question_no: String::new(),
        recognized_answer,
        options: option_details,
        confidence: round_to_fixed((max_ratio / 0.45).min(1.0), 2),
        is_blank: false,
    }
}

/* =====================================================================
 * 四、试卷区域、小题计分与整卷汇总（sheet-types.ts / SheetPanel.tsx）
 * ===================================================================== */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SheetQuestionType {
    #[default]
    Objective,
    Subjective,
}

/// 答题卡上的一个题区模板。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetRegion {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub question_no: String,
    #[serde(default)]
    pub title: String,
    #[serde(rename = "type", default)]
    pub kind: SheetQuestionType,
    #[serde(default)]
    pub full_score: f64,
    #[serde(default)]
    pub rect: NormalizedRect,
    /// 客观题标准答案（如 "B" 或 "ACD"）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard_answer: Option<String>,
    /// 客观题选项数（缺省按 4 项）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_count: Option<usize>,
    /// 主观题评分要点 / 细则
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rubric: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GradeStatus {
    #[default]
    Full,
    Partial,
    Zero,
}

/// 单题批改结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuestionGradeResult {
    #[serde(default)]
    pub manual:bool,
    pub question_no: String,
    #[serde(rename = "type")]
    pub kind: SheetQuestionType,
    pub full_score: f64,
    pub awarded_score: f64,
    pub status: GradeStatus,
    pub student_answer: String,
    pub comment: String,
    pub confidence: f64,
    pub rect: NormalizedRect,
}

/// 整卷批改结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetGradeResult {
    #[serde(default)]
    pub sheet_id: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub student_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub student_id: Option<String>,
    #[serde(default)]
    pub total_score: f64,
    #[serde(default)]
    pub max_score: f64,
    #[serde(default)]
    pub questions: Vec<QuestionGradeResult>,
    #[serde(default)]
    pub graded_at: String,
}

impl SheetGradeResult {
    /// 由逐题结果汇总整卷（总分 = 各题 awardedScore 之和，满分 = 各题 fullScore 之和）。
    pub fn from_questions(
        sheet_id: impl Into<String>,
        file_name: impl Into<String>,
        questions: Vec<QuestionGradeResult>,
        graded_at: impl Into<String>,
    ) -> Self {
        let total_score = questions.iter().map(|q| q.awarded_score).sum();
        let max_score = questions.iter().map(|q| q.full_score).sum();
        Self {
            sheet_id: sheet_id.into(),
            file_name: file_name.into(),
            student_name: None,
            student_id: None,
            total_score,
            max_score,
            questions,
            graded_at: graded_at.into(),
        }
    }
}

/// 客观题本地计分（0 Token），完整复刻 `SheetPanel.tsx` 的 `gradeCurrentSheet` 客观分支。
///
/// - 标准答案先 `trim().to_uppercase()`；为空时**拒绝判分**：
///   0 分、status=zero、confidence=0、评语提示「未配置标准答案，拒绝判分（需人工复核）」，
///   绝不拿臆造的标准答案把学生全判错。
/// - 学生答案与标准答案完全相等 → 满分 + full；否则 0 分 + zero。
/// - 空白学生答案在展示字段里写 `(未作答)`，评语里写 `[空]`。
pub fn grade_objective_region(region: &SheetRegion, omr: &OmrResult) -> QuestionGradeResult {
    let standard = region
        .standard_answer
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_uppercase();
    let student = omr.recognized_answer.as_str();
    let student_answer = if student.is_empty() {
        "(未作答)".to_string()
    } else {
        student.to_string()
    };

    if standard.is_empty() {
        return QuestionGradeResult {
            manual:false,
            question_no: region.question_no.clone(),
            kind: SheetQuestionType::Objective,
            full_score: region.full_score,
            awarded_score: 0.0,
            status: GradeStatus::Zero,
            student_answer,
            comment: "未配置标准答案，拒绝判分（需人工复核）".to_string(),
            confidence: 0.0,
            rect: region.rect,
        };
    }

    let is_correct = student == standard;
    let awarded = if is_correct { region.full_score } else { 0.0 };
    let comment = if is_correct {
        "填涂准确，答案完全正确".to_string()
    } else {
        let shown = if student.is_empty() { "空" } else { student };
        format!("填涂为 [{}]，标准答案为 [{}]", shown, standard)
    };

    QuestionGradeResult {
        manual:false,
        question_no: region.question_no.clone(),
        kind: SheetQuestionType::Objective,
        full_score: region.full_score,
        awarded_score: awarded,
        status: if is_correct {
            GradeStatus::Full
        } else {
            GradeStatus::Zero
        },
        student_answer,
        comment,
        confidence: omr.confidence,
        rect: region.rect,
    }
}

/// 客观题一步到位：用题区自带的 `option_count`（缺省 4）跑 OMR，再本地计分。
///
/// 等价于 `SheetPanel.tsx` 里：
/// `detectBubbleMarks(imageDataToGrayscaleMatrix(...), { optionCount })` → 比对标准答案。
pub fn grade_objective_region_from_matrix(
    region: &SheetRegion,
    grayscale_matrix: &[Vec<u8>],
) -> QuestionGradeResult {
    let opts = OmrEngineOptions {
        option_count: region.option_count.unwrap_or(4),
        ..OmrEngineOptions::default()
    };
    let omr = detect_bubble_marks(grayscale_matrix, &opts);
    grade_objective_region(region, &omr)
}

/// 主观题计分（AI 返回分数后的纯逻辑部分）。
///
/// 对应 `SheetPanel.tsx` 主观分支：
/// - 分数必须存在且有限，否则 0 分、zero、评语「AI 未返回有效分数，本题未评分（需人工复核）」；
/// - 有效分数：`awarded == full_score` → full，`> 0` → partial，否则 zero；
/// - 评语为空/缺失时兜底为「AI 智能评分完成」；confidence 缺失时兜底 0.8；
/// - 学生答案固定展示为 `(手写作答切片)`。
pub fn grade_subjective_region(
    region: &SheetRegion,
    ai_score: Option<f64>,
    ai_comment: Option<&str>,
    ai_confidence: Option<f64>,
) -> QuestionGradeResult {
    let valid_score = ai_score.filter(|v| v.is_finite());
    let has_score = valid_score.is_some();
    let awarded = valid_score.unwrap_or(0.0);

    let status = if !has_score {
        GradeStatus::Zero
    } else if awarded == region.full_score {
        GradeStatus::Full
    } else if awarded > 0.0 {
        GradeStatus::Partial
    } else {
        GradeStatus::Zero
    };

    let comment = if has_score {
        ai_comment
            .filter(|c| !c.is_empty())
            .unwrap_or("AI 智能评分完成")
            .to_string()
    } else {
        "AI 未返回有效分数，本题未评分（需人工复核）".to_string()
    };

    QuestionGradeResult {
        manual:false,
        question_no: region.question_no.clone(),
        kind: SheetQuestionType::Subjective,
        full_score: region.full_score,
        awarded_score: awarded,
        status,
        student_answer: "(手写作答切片)".to_string(),
        comment,
        confidence: if has_score {
            ai_confidence.unwrap_or(0.8)
        } else {
            0.0
        },
        rect: region.rect,
    }
}

/// 主观题 AI 调用异常时的兜底结果：不造分，记 0 分 + 待人工复核。
pub fn failed_subjective_region(region: &SheetRegion) -> QuestionGradeResult {
    QuestionGradeResult {
        manual:false,
        question_no: region.question_no.clone(),
        kind: SheetQuestionType::Subjective,
        full_score: region.full_score,
        awarded_score: 0.0,
        status: GradeStatus::Zero,
        student_answer: "(未评分)".to_string(),
        comment: "AI 评分失败，本题未评分（需人工复核；配置 API Key 后重试）".to_string(),
        confidence: 0.0,
        rect: region.rect,
    }
}

/* =====================================================================
 * 五、教师小键盘批改流状态机（sheet/keypad.ts）
 * ===================================================================== */

/// 小键盘分值缓冲区。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeypadState {
    pub buffer: String,
    pub enabled: bool,
}

impl Default for KeypadState {
    fn default() -> Self {
        initial_keypad_state(true)
    }
}

impl KeypadState {
    /// 把缓冲区解析为分值；空串 / 非法数字 / 非有限值返回 `None`（不静默当 0 分）。
    ///
    /// TS 版没有这一步（由面板自己 `Number(...)`），这里补一个纯函数方便 UI 在
    /// Enter 提交时安全取值。
    pub fn score(&self) -> Option<f64> {
        if self.buffer.is_empty() {
            return None;
        }
        self.buffer.parse::<f64>().ok().filter(|v| v.is_finite())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeypadAction {
    Digit(char),
    Backspace,
    Clear,
    Toggle { enabled: Option<bool> },
}

/// 键盘动作的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeypadEvent {
    Commit,
    Next,
    Cancel,
    Digit(char),
}

pub fn initial_keypad_state(enabled: bool) -> KeypadState {
    KeypadState {
        buffer: String::new(),
        enabled,
    }
}

/// 小键盘状态 reducer。
///
/// - `Toggle` 任何时候都生效，切换 enabled 并清空缓冲区；
/// - 禁用状态下其余动作直接原样返回；
/// - `Digit` 忽略重复小数点，缓冲区长度上限 6（防溢出）；不额外校验字符，
///   与 TS 版保持逐字一致（调用方应先经 `parse_keypad_event` 过滤）。
pub fn keypad_reducer(state: &KeypadState, action: &KeypadAction) -> KeypadState {
    if let KeypadAction::Toggle { enabled } = action {
        return KeypadState {
            buffer: String::new(),
            enabled: enabled.unwrap_or(!state.enabled),
        };
    }

    if !state.enabled {
        return state.clone();
    }

    match action {
        KeypadAction::Digit(ch) => {
            if *ch == '.' && state.buffer.contains('.') {
                return state.clone(); // 防止重复输入小数点
            }
            if state.buffer.chars().count() >= 6 {
                return state.clone(); // 限制分值字符串长度防溢出
            }
            let mut buffer = state.buffer.clone();
            buffer.push(*ch);
            KeypadState {
                buffer,
                enabled: state.enabled,
            }
        }
        KeypadAction::Backspace => {
            let mut buffer = state.buffer.clone();
            buffer.pop();
            KeypadState {
                buffer,
                enabled: state.enabled,
            }
        }
        KeypadAction::Clear => KeypadState {
            buffer: String::new(),
            enabled: state.enabled,
        },
        KeypadAction::Toggle { .. } => state.clone(),
    }
}

/// 把键盘按键解析为批改动作；焦点位于 INPUT / TEXTAREA 时不拦截任何按键。
///
/// 映射：Enter → Commit，空格 → Next，Escape → Cancel，单个 `[0-9.]` → Digit，
/// 其余返回 `None`。标签名大小写不敏感。
pub fn parse_keypad_event(key: &str, event_target_tag_name: Option<&str>) -> Option<KeypadEvent> {
    if let Some(tag) = event_target_tag_name {
        let tag = tag.to_uppercase();
        if tag == "INPUT" || tag == "TEXTAREA" {
            return None;
        }
    }

    match key {
        "Enter" => Some(KeypadEvent::Commit),
        " " => Some(KeypadEvent::Next),
        "Escape" => Some(KeypadEvent::Cancel),
        _ => {
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) if ch.is_ascii_digit() || ch == '.' => {
                    Some(KeypadEvent::Digit(ch))
                }
                _ => None,
            }
        }
    }
}

/* =====================================================================
 * 六、红笔批注与印章（sheet/annotate.ts）
 * ===================================================================== */

/// 默认红笔颜色。
pub const RED_INK_COLOR: &str = "#d92626";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StampType {
    Checkmark,
    Cross,
    HalfCheck,
    ScoreBadge,
    TotalBadge,
    TextComment,
}

/// 批注印章（相对坐标 0..1，由 UI 乘以画布宽高）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnotationStamp {
    #[serde(rename = "type")]
    pub kind: StampType,
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// 与 JS 模板字符串 `${n}` 对齐的数字展示（避免 Rust 把 -0.0 打成 "-0"）。
fn format_number(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else {
        format!("{}", value)
    }
}

/// 评语超过 25 个字符时截成前 24 个字符 + '…'（与 TS 版 `length > 25` 对应）。
fn render_comment_text(comment: &str) -> String {
    let chars: Vec<char> = comment.chars().collect();
    if chars.len() > 25 {
        let mut text: String = chars[..24].iter().collect();
        text.push('…');
        text
    } else {
        comment.to_string()
    }
}

/// 根据整卷批改结果生成所有红笔批注图元。
///
/// 生成顺序与 TS 版一致：
/// 1. 卷头总分大印章（右上角 0.82, 0.05，text = "85分"）；
/// 2. 逐题：状态标记（full→checkmark / zero→cross / 其余→half_check）、
///    分值徽章（x = min(0.95, markX + 0.04)，text = "+6"）；
/// 3. 非满分且评语非空时追加 text_comment（x = rect.x + 0.02, y = rect.y + 0.85*height）。
pub fn generate_stamps_for_sheet(sheet: &SheetGradeResult) -> Vec<AnnotationStamp> {
    let mut stamps = Vec::new();

    // 1. 卷头总分大印章（默认右上角）
    stamps.push(AnnotationStamp {
        kind: StampType::TotalBadge,
        x: 0.82,
        y: 0.05,
        score: Some(sheet.total_score),
        text: Some(format!("{}分", format_number(sheet.total_score))),
        color: Some(RED_INK_COLOR.to_string()),
    });

    // 2. 逐题打勾 / 打叉 / 半勾与分值徽章
    for q in &sheet.questions {
        let rect = q.rect;
        // 标记置于题区右上偏内侧
        let mark_x = rect.x + rect.width * 0.85;
        let mark_y = rect.y + rect.height * 0.25;

        let (kind, score) = match q.status {
            GradeStatus::Full => (StampType::Checkmark, q.awarded_score),
            GradeStatus::Zero => (StampType::Cross, 0.0),
            GradeStatus::Partial => (StampType::HalfCheck, q.awarded_score),
        };
        stamps.push(AnnotationStamp {
            kind,
            x: mark_x,
            y: mark_y,
            score: Some(score),
            text: None,
            color: Some(RED_INK_COLOR.to_string()),
        });

        // 分值徽章
        stamps.push(AnnotationStamp {
            kind: StampType::ScoreBadge,
            x: (mark_x + 0.04).min(0.95),
            y: mark_y,
            score: Some(q.awarded_score),
            text: Some(format!("+{}", format_number(q.awarded_score))),
            color: Some(RED_INK_COLOR.to_string()),
        });

        // 若有失分评语，显示简评
        if !q.comment.is_empty() && q.status != GradeStatus::Full {
            stamps.push(AnnotationStamp {
                kind: StampType::TextComment,
                x: rect.x + 0.02,
                y: rect.y + rect.height * 0.85,
                score: None,
                text: Some(render_comment_text(&q.comment)),
                color: Some(RED_INK_COLOR.to_string()),
            });
        }
    }

    stamps
}

/// 像素坐标点。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// 像素坐标矩形。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextBaseline {
    Bottom,
    Middle,
}

/// `drawStamp` 的纯数据版本：UI 按顺序执行这些绘制指令即可。
///
/// 坐标均为画布像素；所有描边使用 round lineCap / lineJoin（与 Canvas 版一致）。
#[derive(Debug, Clone, PartialEq)]
pub enum DrawOp {
    /// 连续折线路径（moveTo 首点 → 依次 lineTo → stroke）。
    Polyline {
        points: Vec<Point>,
        line_width: f64,
        color: String,
    },
    /// 单条直线段（moveTo → lineTo → stroke）。
    Line {
        from: Point,
        to: Point,
        line_width: f64,
        color: String,
    },
    /// 空心圆描边（arc 0..2π → stroke）。
    Circle {
        center: Point,
        radius: f64,
        line_width: f64,
        color: String,
    },
    /// 实心矩形（fillRect）。
    FillRect { rect: Rect, color: String },
    /// 文本（fillText），含字体大小、粗细、对齐与基线。
    Text {
        text: String,
        x: f64,
        y: f64,
        font_size: f64,
        bold: bool,
        align: TextAlign,
        baseline: TextBaseline,
        color: String,
    },
}

/// 生成单枚印章的绘制指令（Canvas 2D `drawStamp` 的纯几何移植）。
///
/// 坐标换算：`px = stamp.x * canvas_width`，`py = stamp.y * canvas_height`。
/// `measure_text(text, font_size, bold) -> 像素宽度` 仅用于 `text_comment` 的
/// 半透明白底矩形（TS 用 `ctx.measureText(...).width`）；其余图元不会调用它。
/// 若没有真实字体度量，可传入按字符数估算的闭包。
pub fn draw_stamp_ops(
    stamp: &AnnotationStamp,
    canvas_width: f64,
    canvas_height: f64,
    measure_text: &dyn Fn(&str, f64, bool) -> f64,
) -> Vec<DrawOp> {
    let px = stamp.x * canvas_width;
    let py = stamp.y * canvas_height;
    let color = stamp
        .color
        .clone()
        .unwrap_or_else(|| RED_INK_COLOR.to_string());

    match stamp.kind {
        StampType::Checkmark => {
            // 飘逸红勾
            let line_width = (canvas_width * 0.0035).max(3.0);
            vec![DrawOp::Polyline {
                points: vec![
                    Point::new(px - 14.0, py + 2.0),
                    Point::new(px - 4.0, py + 14.0),
                    Point::new(px + 22.0, py - 18.0),
                ],
                line_width,
                color,
            }]
        }
        StampType::Cross => {
            // 红叉：两条独立对角线
            let line_width = (canvas_width * 0.0035).max(3.0);
            let size = 12.0;
            vec![
                DrawOp::Line {
                    from: Point::new(px - size, py - size),
                    to: Point::new(px + size, py + size),
                    line_width,
                    color: color.clone(),
                },
                DrawOp::Line {
                    from: Point::new(px + size, py - size),
                    to: Point::new(px - size, py + size),
                    line_width,
                    color,
                },
            ]
        }
        StampType::HalfCheck => {
            // 半勾 + 右侧小短横表示折分
            let line_width = (canvas_width * 0.0035).max(3.0);
            vec![
                DrawOp::Polyline {
                    points: vec![
                        Point::new(px - 12.0, py + 2.0),
                        Point::new(px - 3.0, py + 12.0),
                        Point::new(px + 14.0, py - 6.0),
                    ],
                    line_width,
                    color: color.clone(),
                },
                DrawOp::Line {
                    from: Point::new(px + 18.0, py - 6.0),
                    to: Point::new(px + 26.0, py - 6.0),
                    line_width,
                    color,
                },
            ]
        }
        StampType::ScoreBadge => {
            // 红圈分值
            let radius = 16.0;
            let text = stamp
                .text
                .clone()
                .unwrap_or_else(|| format_number(stamp.score.unwrap_or(0.0)));
            vec![
                DrawOp::Circle {
                    center: Point::new(px, py),
                    radius,
                    line_width: 2.0,
                    color: color.clone(),
                },
                DrawOp::Text {
                    text,
                    x: px,
                    y: py,
                    font_size: 15.0,
                    bold: true,
                    align: TextAlign::Center,
                    baseline: TextBaseline::Middle,
                    color,
                },
            ]
        }
        StampType::TotalBadge => {
            // 卷头总分大印章（双圈）
            let outer_r = 36.0;
            let inner_r = 32.0;
            let text = stamp
                .text
                .clone()
                .unwrap_or_else(|| format_number(stamp.score.unwrap_or(0.0)));
            vec![
                DrawOp::Circle {
                    center: Point::new(px, py),
                    radius: outer_r,
                    line_width: 3.0,
                    color: color.clone(),
                },
                DrawOp::Circle {
                    center: Point::new(px, py),
                    radius: inner_r,
                    line_width: 1.5,
                    color: color.clone(),
                },
                DrawOp::Text {
                    text,
                    x: px,
                    y: py,
                    font_size: 24.0,
                    bold: true,
                    align: TextAlign::Center,
                    baseline: TextBaseline::Middle,
                    color,
                },
            ]
        }
        StampType::TextComment => {
            // 空文字不产生任何绘制（对应 TS 的 if (stamp.text)）
            let Some(text) = stamp.text.as_ref().filter(|t| !t.is_empty()) else {
                return Vec::new();
            };
            let text_width = measure_text(text, 13.0, false);
            vec![
                // 淡淡的半透明白底，防止背景杂色遮挡文字
                DrawOp::FillRect {
                    rect: Rect {
                        x: px - 2.0,
                        y: py - 14.0,
                        width: text_width + 4.0,
                        height: 16.0,
                    },
                    color: "rgba(255, 255, 255, 0.85)".to_string(),
                },
                DrawOp::Text {
                    text: text.clone(),
                    x: px,
                    y: py,
                    font_size: 13.0,
                    bold: false,
                    align: TextAlign::Left,
                    baseline: TextBaseline::Bottom,
                    color,
                },
            ]
        }
    }
}

/// 依次生成整组印章的绘制指令（对应 TS `renderStamps`）。
pub fn render_stamps_ops(
    stamps: &[AnnotationStamp],
    canvas_width: f64,
    canvas_height: f64,
    measure_text: &dyn Fn(&str, f64, bool) -> f64,
) -> Vec<DrawOp> {
    let mut ops = Vec::new();
    for stamp in stamps {
        ops.extend(draw_stamp_ops(
            stamp,
            canvas_width,
            canvas_height,
            measure_text,
        ));
    }
    ops
}

/* =====================================================================
 * 七、测试：逐项移植 TS 断言 + SheetPanel 计分与仿真用例
 * ===================================================================== */

#[cfg(test)]
mod tests {
    use super::*;

    /* ------------------------- crop.test.ts ------------------------- */

    #[test]
    fn crop_clamp_bounds() {
        assert_eq!(clamp(0.5, 0.0, 1.0), 0.5);
        assert_eq!(clamp(-0.2, 0.0, 1.0), 0.0);
        assert_eq!(clamp(1.5, 0.0, 1.0), 1.0);
    }

    #[test]
    fn crop_sanitize_normalized_rect_clamps_overflow() {
        let normal = sanitize_normalized_rect(NormalizedRect {
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.4,
        });
        assert_eq!(normal.x, 0.1);
        assert_eq!(normal.y, 0.2);
        assert_eq!(normal.width, 0.3);
        assert_eq!(normal.height, 0.4);

        // 超出右边界截断
        let overflow = sanitize_normalized_rect(NormalizedRect {
            x: 0.8,
            y: 0.5,
            width: 0.5,
            height: 0.2,
        });
        assert_eq!(overflow.x, 0.8);
        assert_eq!(overflow.width, 0.2);
        assert_eq!(overflow.y, 0.5);
        assert_eq!(overflow.height, 0.2);

        // 负宽高被截成 0 后抬到最小 0.001，不翻转坐标
        let negative = sanitize_normalized_rect(NormalizedRect {
            x: 0.2,
            y: 0.3,
            width: -0.5,
            height: -0.4,
        });
        assert_eq!(negative.x, 0.2);
        assert_eq!(negative.y, 0.3);
        assert_eq!(negative.width, 0.001);
        assert_eq!(negative.height, 0.001);
    }

    #[test]
    fn crop_to_pixel_rect_maps_to_container_pixels() {
        let pixel = to_pixel_rect(
            NormalizedRect {
                x: 0.1,
                y: 0.2,
                width: 0.5,
                height: 0.3,
            },
            1000.0,
            2000.0,
        );
        assert_eq!(pixel.x, 100);
        assert_eq!(pixel.y, 400);
        assert_eq!(pixel.width, 500);
        assert_eq!(pixel.height, 600);
    }

    #[test]
    fn crop_to_pixel_rect_keeps_at_least_one_pixel() {
        let pixel = to_pixel_rect(
            NormalizedRect {
                x: 0.0,
                y: 0.0,
                width: 0.00001,
                height: 0.00001,
            },
            100.0,
            100.0,
        );
        assert_eq!(pixel.width, 1);
        assert_eq!(pixel.height, 1);
    }

    #[test]
    fn crop_is_point_in_rect_is_inclusive() {
        let rect = NormalizedRect {
            x: 0.2,
            y: 0.2,
            width: 0.4,
            height: 0.4,
        };
        assert!(is_point_in_rect(0.3, 0.3, rect));
        assert!(is_point_in_rect(0.2, 0.2, rect));
        assert!(is_point_in_rect(0.6, 0.6, rect));

        assert!(!is_point_in_rect(0.1, 0.3, rect));
        assert!(!is_point_in_rect(0.7, 0.3, rect));
        assert!(!is_point_in_rect(0.3, 0.7, rect));
    }

    #[test]
    fn crop_region_geometry_matches_pure_fallback() {
        // 对应 TS 的 Node 降级分支：fakeCanvas 1000x1500 上的切片尺寸
        let pixel = to_pixel_rect(
            NormalizedRect {
                x: 0.1,
                y: 0.1,
                width: 0.4,
                height: 0.2,
            },
            1000.0,
            1500.0,
        );
        assert_eq!(pixel.x, 100);
        assert_eq!(pixel.y, 150);
        assert_eq!(pixel.width, 400);
        assert_eq!(pixel.height, 300);
    }

    /* ------------------------ gray-stats.test.ts ------------------------ */

    fn solid_rgba(w: usize, h: usize, gray: u8) -> Vec<u8> {
        let mut px = vec![0u8; w * h * 4];
        for chunk in px.chunks_exact_mut(4) {
            chunk[0] = gray;
            chunk[1] = gray;
            chunk[2] = gray;
            chunk[3] = 255;
        }
        px
    }

    #[test]
    fn gray_stats_pure_white() {
        let s = stats_from_image_data(&solid_rgba(40, 30, 255), None).expect("stats");
        assert!((s.mean - 255.0).abs() < 1e-5);
        assert_eq!(s.std_dev, 0.0);
        assert_eq!(s.samples, 40 * 30);
    }

    #[test]
    fn gray_stats_pure_black() {
        let s = stats_from_image_data(&solid_rgba(40, 30, 0), None).expect("stats");
        assert_eq!(s.mean, 0.0);
        assert_eq!(s.std_dev, 0.0);
    }

    #[test]
    fn gray_stats_checkerboard_has_content() {
        let w = 32usize;
        let h = 32usize;
        let mut px = vec![0u8; w * h * 4];
        for i in 0..w * h {
            let v: u8 = if (i / w + i % w) % 2 == 0 { 0 } else { 255 };
            px[i * 4] = v;
            px[i * 4 + 1] = v;
            px[i * 4 + 2] = v;
            px[i * 4 + 3] = 255;
        }
        let s = stats_from_image_data(&px, None).expect("stats");
        assert!((s.mean - 127.5).abs() < 0.1);
        assert!(s.std_dev > 6.0);
    }

    #[test]
    fn gray_stats_sampling_is_deterministic() {
        let mut px = solid_rgba(500, 400, 200);
        // 中途撒一些暗点，制造非零方差
        for i in (0..px.len()).step_by(400 * 4) {
            px[i] = 30;
        }
        let a = stats_from_image_data(&px, None);
        let b = stats_from_image_data(&px, None);
        assert_eq!(a, b);
        assert!(a.is_some());
    }

    #[test]
    fn gray_stats_large_image_is_downsampled() {
        let s = stats_from_image_data(&solid_rgba(3000, 4000, 128), None).expect("stats");
        assert!(s.samples <= 50_000);
        assert!(s.samples >= 1);
        assert!((s.mean - 128.0).abs() < 1.0);
    }

    #[test]
    fn gray_stats_rejects_empty_or_short_input() {
        assert!(stats_from_image_data(&[], None).is_none());
        assert!(stats_from_image_data(&[1, 2, 3], None).is_none());
        assert!(stats_from_rgba_f64(&[], None).is_none());
        assert!(stats_from_rgba_f64(&[1.0, 2.0, 3.0], None).is_none());
    }

    #[test]
    fn gray_stats_rejects_nan_pixels() {
        // 普通数组伪装像素：0 号像素的 r 通道是真正的 NaN
        let fake = [
            f64::NAN,
            0.0,
            0.0,
            255.0,
            100.0,
            100.0,
            100.0,
            255.0,
        ];
        assert!(stats_from_rgba_f64(&fake, None).is_none());
    }

    #[test]
    fn gray_stats_does_not_mutate_input() {
        let px = solid_rgba(10, 10, 128);
        let snapshot = px.clone();
        let _ = stats_from_image_data(&px, None);
        assert_eq!(px, snapshot);
    }

    #[test]
    fn gray_stats_step_zero_is_treated_as_one() {
        let s = stats_from_image_data(&solid_rgba(10, 10, 128), Some(0)).expect("stats");
        assert_eq!(s.samples, 100);
    }

    #[test]
    fn blank_verdict_unknown_when_stats_missing_or_invalid() {
        assert_eq!(classify_blank_paper(None), BlankVerdict::Unknown);
        let no_samples = GrayStats {
            mean: 100.0,
            std_dev: 0.0,
            samples: 0,
        };
        assert_eq!(classify_blank_paper(Some(&no_samples)), BlankVerdict::Unknown);
        let nan_mean = GrayStats {
            mean: f64::NAN,
            std_dev: 0.0,
            samples: 10,
        };
        assert_eq!(classify_blank_paper(Some(&nan_mean)), BlankVerdict::Unknown);
        let inf_sd = GrayStats {
            mean: 100.0,
            std_dev: f64::INFINITY,
            samples: 10,
        };
        assert_eq!(classify_blank_paper(Some(&inf_sd)), BlankVerdict::Unknown);
    }

    #[test]
    fn blank_verdict_uses_strict_stddev_threshold() {
        let just_blank = GrayStats {
            mean: 250.0,
            std_dev: 5.99,
            samples: 10,
        };
        assert_eq!(
            classify_blank_paper(Some(&just_blank)),
            BlankVerdict::Blank
        );
        let at_threshold = GrayStats {
            mean: 250.0,
            std_dev: 6.0,
            samples: 10,
        };
        assert_eq!(
            classify_blank_paper(Some(&at_threshold)),
            BlankVerdict::Usable
        );
        let content = GrayStats {
            mean: 200.0,
            std_dev: 30.0,
            samples: 10,
        };
        assert_eq!(
            classify_blank_paper(Some(&content)),
            BlankVerdict::Usable
        );
    }

    /* -------------------------- omr.test.ts -------------------------- */

    fn blank_paper(width: usize, height: usize) -> Vec<Vec<u8>> {
        vec![vec![240u8; width]; height]
    }

    fn fill_option(matrix: &mut [Vec<u8>], option_index: usize, option_count: usize, darkness: u8) {
        let width = matrix[0].len();
        let height = matrix.len();
        let slot_w = width as f64 / option_count as f64;
        let start_x = (option_index as f64 * slot_w + slot_w * 0.2).floor() as usize;
        let end_x = (((option_index + 1) as f64 * slot_w - slot_w * 0.2).floor() as usize).min(width);
        let start_y = (height as f64 * 0.2).floor() as usize;
        let end_y = (height as f64 * 0.8).floor() as usize;

        for y in start_y..end_y {
            for x in start_x..end_x {
                matrix[y][x] = darkness;
            }
        }
    }

    #[test]
    fn omr_blank_paper_is_blank() {
        let matrix = blank_paper(200, 40);
        let result = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert!(result.is_blank);
        assert_eq!(result.recognized_answer, "");
        assert!(result.confidence > 0.9);
        assert!(result.options.iter().all(|o| !o.is_filled));
    }

    #[test]
    fn omr_detects_b_in_second_slot() {
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 1, 4, 35);
        let result = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert!(!result.is_blank);
        assert_eq!(result.recognized_answer, "B");
        assert!(result.options[1].is_filled);
        assert!(!result.options[0].is_filled);
        assert!(!result.options[2].is_filled);
        assert!(!result.options[3].is_filled);
        assert!(result.confidence > 0.6);
    }

    #[test]
    fn omr_detects_a_in_first_slot() {
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 0, 4, 30);
        let result = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert!(!result.is_blank);
        assert_eq!(result.recognized_answer, "A");
        assert!(result.options[0].is_filled);
    }

    #[test]
    fn omr_detects_d_in_fourth_slot() {
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 3, 4, 30);
        let result = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert!(!result.is_blank);
        assert_eq!(result.recognized_answer, "D");
        assert!(result.options[3].is_filled);
    }

    #[test]
    fn omr_multiple_choice_returns_ac_in_order() {
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 0, 4, 35);
        fill_option(&mut matrix, 2, 4, 35);
        let opts = OmrEngineOptions {
            option_count: 4,
            allow_multiple: true,
            ..OmrEngineOptions::default()
        };
        let result = detect_bubble_marks(&matrix, &opts);
        assert!(!result.is_blank);
        assert_eq!(result.recognized_answer, "AC");
        assert!(result.options[0].is_filled);
        assert!(!result.options[1].is_filled);
        assert!(result.options[2].is_filled);
        assert!(!result.options[3].is_filled);
    }

    #[test]
    fn omr_single_choice_filters_weak_stray_mark() {
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 1, 4, 20); // 浓墨填 B
        fill_option(&mut matrix, 0, 4, 140); // A 处微弱浅痕
        let result = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert_eq!(result.recognized_answer, "B");
    }

    #[test]
    fn omr_supports_five_options() {
        let mut matrix = blank_paper(250, 40);
        fill_option(&mut matrix, 4, 5, 30);
        let opts = OmrEngineOptions {
            option_count: 5,
            ..OmrEngineOptions::default()
        };
        let result = detect_bubble_marks(&matrix, &opts);
        assert_eq!(result.recognized_answer, "E");
        assert_eq!(result.options.len(), 5);
        assert_eq!(result.options[4].option, "E");
        assert!(result.options[4].is_filled);
    }

    #[test]
    fn omr_empty_matrix_is_safe() {
        let res1 = detect_bubble_marks(&[], &OmrEngineOptions::default());
        assert!(res1.is_blank);
        assert_eq!(res1.recognized_answer, "");

        let res2 = detect_bubble_marks(&[Vec::new()], &OmrEngineOptions::default());
        assert!(res2.is_blank);
        assert_eq!(res2.recognized_answer, "");
    }

    #[test]
    fn omr_image_data_to_grayscale_matrix_uses_bt601() {
        let raw = [
            255u8, 0, 0, 255, // (0,0) Red: 0.299*255 = 76
            0, 255, 0, 255, // (1,0) Green: 0.587*255 = 150
            0, 0, 255, 255, // (0,1) Blue: 0.114*255 = 29
            255, 255, 255, 255, // (1,1) White: 255
        ];
        let gray = image_data_to_grayscale_matrix(&raw, 2, 2);
        assert_eq!(gray.len(), 2);
        assert_eq!(gray[0].len(), 2);
        assert_eq!(gray[0][0], 76);
        assert_eq!(gray[0][1], 150);
        assert_eq!(gray[1][0], 29);
        assert_eq!(gray[1][1], 255);
    }

    /* ------------------- sim/sim-omr.test.ts（S1 仿真） ------------------- */

    /// 与 `sim/lib/bubbles.ts` 相同的确定性伪随机数。
    fn mulberry32(seed: u32) -> impl FnMut() -> f64 {
        let mut a = seed;
        move || {
            a = a.wrapping_add(0x6d2b79f5);
            let mut t = a;
            t = (t ^ (t >> 15)).wrapping_mul(t | 1);
            t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
            ((t ^ (t >> 14)) as f64) / 4294967296.0
        }
    }

    #[derive(Clone)]
    struct BubbleSpec {
        truth: Vec<char>,
        stray_marks: Vec<char>,
        option_count: usize,
        ink_gray: f64,
        shadow: f64,
        noise: f64,
        paper_gray: f64,
        row_height: usize,
        slot_width: usize,
    }

    impl Default for BubbleSpec {
        fn default() -> Self {
            Self {
                truth: Vec::new(),
                stray_marks: Vec::new(),
                option_count: 4,
                ink_gray: 45.0,
                shadow: 0.0,
                noise: 0.0,
                paper_gray: 255.0,
                row_height: 48,
                slot_width: 56,
            }
        }
    }

    /// 与 `renderBubbleRow` 相同布局的合成灰度矩阵。
    fn render_bubble_row(spec: &BubbleSpec, seed: u32) -> Vec<Vec<u8>> {
        let option_count = spec.option_count;
        let row_height = spec.row_height;
        let slot_width = spec.slot_width;
        let width = slot_width * option_count;
        let mut rng = mulberry32(seed);

        let mut marks = spec.truth.clone();
        marks.extend(spec.stray_marks.iter().copied());

        let radius = row_height.min(slot_width) as f64 * 0.42;
        let cy = row_height as f64 / 2.0;

        let mut matrix = Vec::with_capacity(row_height);
        for y in 0..row_height {
            let mut row = Vec::with_capacity(width);
            for x in 0..width {
                let mut v = spec.paper_gray
                    - spec.shadow
                        * (1.0 - x as f64 / width as f64)
                        * (1.0 - y as f64 / row_height as f64);
                for i in 0..option_count {
                    let label = (b'A' + i as u8) as char;
                    let cx = i as f64 * slot_width as f64 + slot_width as f64 / 2.0;
                    let dx = x as f64 - cx;
                    let dy = y as f64 - cy;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d <= radius {
                        if marks.contains(&label) {
                            let edge = d / radius;
                            let depth = 1.0 - 0.25 * edge * edge;
                            v = v.min(spec.ink_gray * depth + (1.0 - depth) * v);
                        } else if d > radius - 1.6 && d <= radius + 0.4 {
                            v = v.min(spec.paper_gray - 25.0);
                        }
                    }
                }
                if spec.noise > 0.0 {
                    v += (rng() * 2.0 - 1.0) * spec.noise;
                }
                let clamped = 0.0f64.max(v.min(255.0));
                row.push(clamped.round() as u8);
            }
            matrix.push(row);
        }
        matrix
    }

    fn measure_rows(specs: &[BubbleSpec], allow_multiple: bool) -> (usize, usize) {
        let mut exact = 0usize;
        for (i, spec) in specs.iter().enumerate() {
            let matrix = render_bubble_row(spec, i as u32 + 1);
            let opts = OmrEngineOptions {
                allow_multiple,
                ..OmrEngineOptions::default()
            };
            let res = detect_bubble_marks(&matrix, &opts);
            let want: String = spec.truth.iter().collect();
            if res.recognized_answer == want {
                exact += 1;
            }
        }
        (exact, specs.len())
    }

    fn specs_for_each_truth(count: usize, mut customize: impl FnMut(&mut BubbleSpec)) -> Vec<BubbleSpec> {
        let mut specs = Vec::new();
        for truth in ['A', 'B', 'C', 'D'] {
            for _ in 0..count {
                let mut spec = BubbleSpec {
                    truth: vec![truth],
                    ..BubbleSpec::default()
                };
                customize(&mut spec);
                specs.push(spec);
            }
        }
        specs
    }

    #[test]
    fn sim_clean_single_choice_is_100_percent() {
        let specs = specs_for_each_truth(25, |_| {});
        let (exact, total) = measure_rows(&specs, false);
        assert_eq!(exact, total);
    }

    #[test]
    fn sim_directional_shadow_at_least_95_percent() {
        let specs = specs_for_each_truth(25, |s| s.shadow = 60.0);
        let (exact, total) = measure_rows(&specs, false);
        assert!(
            exact as f64 / total as f64 >= 0.95,
            "shadow exact {exact}/{total}"
        );
    }

    #[test]
    fn sim_noise_and_gray_paper_at_least_95_percent() {
        let noisy = specs_for_each_truth(25, |s| s.noise = 12.0);
        let gray = specs_for_each_truth(25, |s| s.paper_gray = 235.0);
        let (exact_noisy, total_noisy) = measure_rows(&noisy, false);
        let (exact_gray, total_gray) = measure_rows(&gray, false);
        assert!(exact_noisy as f64 / total_noisy as f64 >= 0.95);
        assert!(exact_gray as f64 / total_gray as f64 >= 0.95);
    }

    #[test]
    fn sim_unanswered_rows_must_be_blank() {
        let specs: Vec<BubbleSpec> = (0..40).map(|_| BubbleSpec::default()).collect();
        let (exact, total) = measure_rows(&specs, false);
        assert_eq!(exact, total);
        assert_eq!(total, 40);
    }

    #[test]
    fn sim_multi_select_preserves_answer_order() {
        let specs = vec![
            BubbleSpec {
                truth: vec!['A', 'C'],
                ..BubbleSpec::default()
            },
            BubbleSpec {
                truth: vec!['B', 'D'],
                ..BubbleSpec::default()
            },
            BubbleSpec {
                truth: vec!['A', 'B', 'D'],
                ..BubbleSpec::default()
            },
        ];
        let (exact, total) = measure_rows(&specs, true);
        assert_eq!(exact, total);
    }

    #[test]
    fn sim_light_pencil_170_is_known_blind_spot() {
        let spec = BubbleSpec {
            truth: vec!['B'],
            ink_gray: 170.0,
            ..BubbleSpec::default()
        };
        let matrix = render_bubble_row(&spec, 7);
        let res = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert!(res.is_blank);
        assert_eq!(res.recognized_answer, "");
    }

    #[test]
    fn sim_double_mark_single_mode_returns_two_letters() {
        let spec = BubbleSpec {
            truth: vec!['A'],
            stray_marks: vec!['B'],
            ..BubbleSpec::default()
        };
        let matrix = render_bubble_row(&spec, 11);
        let res = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        assert_eq!(res.recognized_answer, "AB");
        assert!(!res.is_blank);
    }

    /* ------------------------- keypad.test.ts ------------------------- */

    fn press_digit(state: &KeypadState, ch: char) -> KeypadState {
        keypad_reducer(state, &KeypadAction::Digit(ch))
    }

    #[test]
    fn keypad_accumulates_digits_and_decimal_point() {
        let mut state = initial_keypad_state(true);
        state = press_digit(&state, '8');
        assert_eq!(state.buffer, "8");

        state = press_digit(&state, '.');
        state = press_digit(&state, '5');
        assert_eq!(state.buffer, "8.5");

        // 重复输入小数点应被忽略
        state = press_digit(&state, '.');
        assert_eq!(state.buffer, "8.5");
    }

    #[test]
    fn keypad_backspace_and_clear() {
        let mut state = KeypadState {
            buffer: "9.5".to_string(),
            enabled: true,
        };
        state = keypad_reducer(&state, &KeypadAction::Backspace);
        assert_eq!(state.buffer, "9.");

        state = keypad_reducer(&state, &KeypadAction::Clear);
        assert_eq!(state.buffer, "");
    }

    #[test]
    fn keypad_disabled_ignores_input_and_toggle_clears_buffer() {
        let state = KeypadState {
            buffer: String::new(),
            enabled: false,
        };
        let state = press_digit(&state, '5');
        assert_eq!(state.buffer, "");

        // toggle 无参数：翻转 enabled 并清空缓冲区
        let enabled = keypad_reducer(
            &KeypadState {
                buffer: "8".to_string(),
                enabled: false,
            },
            &KeypadAction::Toggle { enabled: None },
        );
        assert!(enabled.enabled);
        assert_eq!(enabled.buffer, "");

        let disabled = keypad_reducer(
            &enabled,
            &KeypadAction::Toggle {
                enabled: Some(false),
            },
        );
        assert!(!disabled.enabled);
        assert_eq!(disabled.buffer, "");
    }

    #[test]
    fn keypad_parse_keypad_event() {
        assert_eq!(parse_keypad_event("Enter", None), Some(KeypadEvent::Commit));
        assert_eq!(parse_keypad_event(" ", None), Some(KeypadEvent::Next));
        assert_eq!(parse_keypad_event("Escape", None), Some(KeypadEvent::Cancel));
        assert_eq!(parse_keypad_event("7", None), Some(KeypadEvent::Digit('7')));
        assert_eq!(parse_keypad_event(".", None), Some(KeypadEvent::Digit('.')));

        // 处于 input 或 textarea 焦点时不拦截
        assert_eq!(parse_keypad_event("7", Some("INPUT")), None);
        assert_eq!(parse_keypad_event("Enter", Some("TEXTAREA")), None);
        assert_eq!(parse_keypad_event(" ", Some("input")), None);
        // 其他标签正常拦截
        assert_eq!(parse_keypad_event("7", Some("body")), Some(KeypadEvent::Digit('7')));
        // 非单个数字/小数点、非快捷键返回 None
        assert_eq!(parse_keypad_event("Backspace", None), None);
        assert_eq!(parse_keypad_event("a", None), None);
        assert_eq!(parse_keypad_event("12", None), None);
    }

    #[test]
    fn keypad_buffer_length_is_capped_at_six() {
        let mut state = initial_keypad_state(true);
        for _ in 0..10 {
            state = press_digit(&state, '1');
        }
        assert_eq!(state.buffer, "111111");
        assert_eq!(state.score(), Some(111111.0));
    }

    #[test]
    fn keypad_score_parse_rejects_empty_or_invalid() {
        assert_eq!(initial_keypad_state(true).score(), None);
        let mut state = initial_keypad_state(true);
        state.buffer = "abc".to_string();
        assert_eq!(state.score(), None);
        state.buffer = "8.5".to_string();
        assert_eq!(state.score(), Some(8.5));
    }

    /* --------------------- SheetPanel 计分与汇总 --------------------- */

    fn region_objective(standard: Option<&str>) -> SheetRegion {
        SheetRegion {
            id: "r-1".to_string(),
            question_no: "1".to_string(),
            title: "第1题".to_string(),
            kind: SheetQuestionType::Objective,
            full_score: 5.0,
            rect: NormalizedRect {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.1,
            },
            standard_answer: standard.map(|s| s.to_string()),
            option_count: Some(4),
            rubric: None,
        }
    }

    fn region_subjective() -> SheetRegion {
        SheetRegion {
            id: "r-3".to_string(),
            question_no: "3".to_string(),
            title: "第3题".to_string(),
            kind: SheetQuestionType::Subjective,
            full_score: 10.0,
            rect: NormalizedRect {
                x: 0.1,
                y: 0.4,
                width: 0.8,
                height: 0.3,
            },
            standard_answer: None,
            option_count: None,
            rubric: Some("评分细则".to_string()),
        }
    }

    fn omr_answer(answer: &str, confidence: f64) -> OmrResult {
        OmrResult {
            question_no: String::new(),
            recognized_answer: answer.to_string(),
            options: Vec::new(),
            confidence,
            is_blank: answer.is_empty(),
        }
    }

    #[test]
    fn grade_objective_refuses_without_standard_answer() {
        let region = region_objective(None);
        let g = grade_objective_region(&region, &omr_answer("B", 0.9));
        assert_eq!(g.awarded_score, 0.0);
        assert_eq!(g.full_score, 5.0);
        assert_eq!(g.status, GradeStatus::Zero);
        assert_eq!(g.confidence, 0.0);
        assert_eq!(g.student_answer, "B");
        assert!(g.comment.contains("未配置标准答案"));
        assert!(g.comment.contains("需人工复核"));

        // 空白标准答案同样拒绝
        let whitespace_region = region_objective(Some("   "));
        let g2 = grade_objective_region(&whitespace_region, &omr_answer("", 0.95));
        assert_eq!(g2.awarded_score, 0.0);
        assert_eq!(g2.student_answer, "(未作答)");
        assert!(g2.comment.contains("未配置标准答案"));
    }

    #[test]
    fn grade_objective_accepts_trimmed_lowercase_standard_answer() {
        let region = region_objective(Some(" b "));
        let g = grade_objective_region(&region, &omr_answer("B", 0.98));
        assert_eq!(g.awarded_score, 5.0);
        assert_eq!(g.status, GradeStatus::Full);
        assert_eq!(g.student_answer, "B");
        assert_eq!(g.comment, "填涂准确，答案完全正确");
        assert_eq!(g.confidence, 0.98);
        assert_eq!(g.kind, SheetQuestionType::Objective);
    }

    #[test]
    fn grade_objective_wrong_or_blank_gets_zero_with_comment() {
        let region = region_objective(Some("C"));

        let wrong = grade_objective_region(&region, &omr_answer("B", 0.7));
        assert_eq!(wrong.awarded_score, 0.0);
        assert_eq!(wrong.status, GradeStatus::Zero);
        assert_eq!(wrong.student_answer, "B");
        assert_eq!(wrong.comment, "填涂为 [B]，标准答案为 [C]");
        assert_eq!(wrong.confidence, 0.7);

        let blank = grade_objective_region(&region, &omr_answer("", 0.95));
        assert_eq!(blank.awarded_score, 0.0);
        assert_eq!(blank.status, GradeStatus::Zero);
        assert_eq!(blank.student_answer, "(未作答)");
        assert_eq!(blank.comment, "填涂为 [空]，标准答案为 [C]");
    }

    #[test]
    fn grade_objective_from_matrix_runs_omr_and_scores() {
        let region = region_objective(Some("B"));
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 1, 4, 35);
        let g = grade_objective_region_from_matrix(&region, &matrix);
        assert_eq!(g.status, GradeStatus::Full);
        assert_eq!(g.awarded_score, 5.0);
        assert_eq!(g.student_answer, "B");
        assert!(g.confidence > 0.6);
    }

    #[test]
    fn grade_subjective_uses_ai_score_and_status() {
        let region = region_subjective();

        let partial = grade_subjective_region(&region, Some(6.0), Some("步骤二未写出公式"), Some(0.85));
        assert_eq!(partial.kind, SheetQuestionType::Subjective);
        assert_eq!(partial.awarded_score, 6.0);
        assert_eq!(partial.status, GradeStatus::Partial);
        assert_eq!(partial.student_answer, "(手写作答切片)");
        assert_eq!(partial.comment, "步骤二未写出公式");
        assert_eq!(partial.confidence, 0.85);

        let full = grade_subjective_region(&region, Some(10.0), None, None);
        assert_eq!(full.awarded_score, 10.0);
        assert_eq!(full.status, GradeStatus::Full);
        assert_eq!(full.comment, "AI 智能评分完成");
        assert_eq!(full.confidence, 0.8);

        let zero = grade_subjective_region(&region, Some(0.0), Some(""), Some(0.5));
        assert_eq!(zero.awarded_score, 0.0);
        assert_eq!(zero.status, GradeStatus::Zero);
        assert_eq!(zero.comment, "AI 智能评分完成");
        assert_eq!(zero.confidence, 0.5);
    }

    #[test]
    fn grade_subjective_missing_or_non_finite_score_is_unscored() {
        let region = region_subjective();
        for score in [None, Some(f64::NAN), Some(f64::INFINITY)] {
            let g = grade_subjective_region(&region, score, Some("不该显示"), Some(0.9));
            assert_eq!(g.awarded_score, 0.0);
            assert_eq!(g.status, GradeStatus::Zero);
            assert_eq!(g.confidence, 0.0);
            assert_eq!(g.comment, "AI 未返回有效分数，本题未评分（需人工复核）");
        }
    }

    #[test]
    fn failed_subjective_region_does_not_fabricate_score() {
        let region = region_subjective();
        let g = failed_subjective_region(&region);
        assert_eq!(g.awarded_score, 0.0);
        assert_eq!(g.status, GradeStatus::Zero);
        assert_eq!(g.student_answer, "(未评分)");
        assert_eq!(g.confidence, 0.0);
        assert!(g.comment.contains("AI 评分失败"));
        assert!(g.comment.contains("需人工复核"));
    }

    #[test]
    fn sheet_grade_result_from_questions_sums_totals() {
        let q1 = grade_objective_region(&region_objective(Some("B")), &omr_answer("B", 0.98));
        let q2 = grade_objective_region(&region_objective(Some("C")), &omr_answer("B", 0.7));
        let q3 = grade_subjective_region(&region_subjective(), Some(6.0), Some("步骤二未写出公式"), Some(0.85));
        let sheet = SheetGradeResult::from_questions(
            "sheet-001",
            "student_01.jpg",
            vec![q1, q2, q3],
            "2026-10-26T17:00:00Z",
        );
        assert_eq!(sheet.total_score, 11.0);
        assert_eq!(sheet.max_score, 20.0);
        assert_eq!(sheet.questions.len(), 3);
        assert_eq!(sheet.student_name, None);
        assert_eq!(sheet.student_id, None);
    }

    /* ------------------------ annotate.test.ts ------------------------ */

    fn mock_sheet() -> SheetGradeResult {
        SheetGradeResult {
            sheet_id: "sheet-001".to_string(),
            file_name: "student_01.jpg".to_string(),
            student_name: Some("张三".to_string()),
            student_id: None,
            total_score: 85.0,
            max_score: 100.0,
            graded_at: "2026-10-26T17:00:00Z".to_string(),
            questions: vec![
                QuestionGradeResult {
                    manual:false,
                    question_no: "1".to_string(),
                    kind: SheetQuestionType::Objective,
                    full_score: 5.0,
                    awarded_score: 5.0,
                    status: GradeStatus::Full,
                    student_answer: "B".to_string(),
                    comment: String::new(),
                    confidence: 0.98,
                    rect: NormalizedRect {
                        x: 0.1,
                        y: 0.2,
                        width: 0.3,
                        height: 0.1,
                    },
                },
                QuestionGradeResult {
                    manual:false,
                    question_no: "2".to_string(),
                    kind: SheetQuestionType::Objective,
                    full_score: 5.0,
                    awarded_score: 0.0,
                    status: GradeStatus::Zero,
                    student_answer: "C".to_string(),
                    comment: "错选C，正确为A".to_string(),
                    confidence: 0.95,
                    rect: NormalizedRect {
                        x: 0.5,
                        y: 0.2,
                        width: 0.3,
                        height: 0.1,
                    },
                },
                QuestionGradeResult {
                    manual:false,
                    question_no: "3".to_string(),
                    kind: SheetQuestionType::Subjective,
                    full_score: 10.0,
                    awarded_score: 6.0,
                    status: GradeStatus::Partial,
                    student_answer: "部分答对".to_string(),
                    comment: "步骤二未写出公式".to_string(),
                    confidence: 0.85,
                    rect: NormalizedRect {
                        x: 0.1,
                        y: 0.4,
                        width: 0.8,
                        height: 0.3,
                    },
                },
            ],
        }
    }

    #[test]
    fn annotate_generate_stamps_for_sheet_emits_total_and_per_question() {
        let stamps = generate_stamps_for_sheet(&mock_sheet());

        // 卷头总分双圈章
        let total = stamps
            .iter()
            .find(|s| s.kind == StampType::TotalBadge)
            .expect("total badge");
        assert_eq!(total.score, Some(85.0));
        assert_eq!(total.text.as_deref(), Some("85分"));
        assert_eq!(total.x, 0.82);
        assert_eq!(total.y, 0.05);
        assert_eq!(total.color.as_deref(), Some(RED_INK_COLOR));

        // 满分题 → checkmark
        let checkmark = stamps
            .iter()
            .find(|s| s.kind == StampType::Checkmark)
            .expect("checkmark");
        assert_eq!(checkmark.score, Some(5.0));
        assert!((checkmark.x - 0.355).abs() < 1e-12);
        assert!((checkmark.y - 0.225).abs() < 1e-12);

        // 零分题 → cross
        let cross = stamps
            .iter()
            .find(|s| s.kind == StampType::Cross)
            .expect("cross");
        assert_eq!(cross.score, Some(0.0));
        assert!((cross.x - 0.755).abs() < 1e-12);

        // 部分分 → half_check
        let half = stamps
            .iter()
            .find(|s| s.kind == StampType::HalfCheck)
            .expect("half check");
        assert_eq!(half.score, Some(6.0));

        // 三枚得分徽章
        let badges: Vec<_> = stamps
            .iter()
            .filter(|s| s.kind == StampType::ScoreBadge)
            .collect();
        assert_eq!(badges.len(), 3);
        assert_eq!(badges[0].text.as_deref(), Some("+5"));
        assert_eq!(badges[1].text.as_deref(), Some("+0"));
        assert_eq!(badges[2].text.as_deref(), Some("+6"));
        assert!((badges[2].x - 0.82).abs() < 1e-12);

        // 扣分评语（full 且 comment 空不生成）
        let comments: Vec<_> = stamps
            .iter()
            .filter(|s| s.kind == StampType::TextComment)
            .collect();
        assert_eq!(comments.len(), 2);
        assert!(comments.iter().any(|s| s
            .text
            .as_deref()
            .map(|t| t.contains("步骤二"))
            .unwrap_or(false)));
    }

    #[test]
    fn annotate_long_comment_is_truncated_to_24_chars_plus_ellipsis() {
        let mut sheet = mock_sheet();
        sheet.questions[2].comment = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉戌亥".to_string();
        let stamps = generate_stamps_for_sheet(&sheet);
        let comment = stamps
            .iter()
            .find(|s| s.kind == StampType::TextComment && s.text.as_deref().unwrap_or("").starts_with('一'))
            .expect("long comment stamp");
        let text = comment.text.as_deref().unwrap();
        assert!(text.ends_with('…'));
        assert_eq!(text.chars().count(), 25);
        assert_eq!(text.chars().take(24).collect::<String>(), "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯");
    }

    #[test]
    fn annotate_draw_stamp_ops_emit_canvas_primitives() {
        let stamps = generate_stamps_for_sheet(&mock_sheet());
        // 与 TS 测试里的 mockCtx.measureText().width = 50 对齐
        let measure = |_text: &str, _size: f64, _bold: bool| 50.0;
        let ops = render_stamps_ops(&stamps, 1000.0, 1400.0, &measure);

        assert!(ops.iter().any(|op| matches!(op, DrawOp::Polyline { .. })));
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Line { .. })));
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Circle { .. })));
        assert!(ops.iter().any(|op| matches!(op, DrawOp::FillRect { .. })));
        assert!(ops.iter().any(|op| matches!(op, DrawOp::Text { .. })));

        // 第一题满分勾：px = 0.355*1000 = 355，py = 0.225*1400 = 315
        let checkmark = ops
            .iter()
            .find_map(|op| match op {
                DrawOp::Polyline { points, line_width, color } if points.len() == 3 && points[0].x == 341.0 => {
                    Some((points.clone(), *line_width, color.clone()))
                }
                _ => None,
            })
            .expect("checkmark polyline");
        assert_eq!(checkmark.0[0], Point::new(341.0, 317.0));
        assert_eq!(checkmark.0[1], Point::new(351.0, 329.0));
        assert_eq!(checkmark.0[2], Point::new(377.0, 297.0));
        assert_eq!((checkmark.1 * 1000.0).round() / 1000.0, 3.5);
        assert_eq!(checkmark.2, RED_INK_COLOR);

        // 总分双圈章：半径 36 / 32，线宽 3 / 1.5，文字 24px 粗体居中
        let outer = ops.iter().find_map(|op| match op {
            DrawOp::Circle { center, radius, line_width, .. }
                if *center == Point::new(820.0, 70.0) && *radius == 36.0 =>
            {
                Some(*line_width)
            }
            _ => None,
        });
        assert_eq!(outer, Some(3.0));
        assert!(ops.iter().any(|op| matches!(
            op,
            DrawOp::Circle { radius, line_width: 1.5, .. } if *radius == 32.0
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            DrawOp::Text { text, x: 820.0, y: 70.0, font_size: 24.0, bold: true, align: TextAlign::Center, baseline: TextBaseline::Middle, .. }
                if text == "85分"
        )));

        // 两条评语各带一个 50+4 宽的白底矩形
        let fill_rects: Vec<_> = ops
            .iter()
            .filter_map(|op| match op {
                DrawOp::FillRect { rect, .. } => Some(*rect),
                _ => None,
            })
            .collect();
        assert_eq!(fill_rects.len(), 2);
        assert_eq!(fill_rects[0].width, 54.0);
        assert_eq!(fill_rects[0].height, 16.0);
    }

    #[test]
    fn annotate_draw_stamp_ops_fallbacks_and_empty_comment() {
        let badge = AnnotationStamp {
            kind: StampType::ScoreBadge,
            x: 0.5,
            y: 0.5,
            score: Some(4.5),
            text: None,
            color: None,
        };
        let ops = draw_stamp_ops(&badge, 1000.0, 1000.0, &|_, _, _| 0.0);
        assert_eq!(ops.len(), 2);
        match &ops[0] {
            DrawOp::Circle { center, radius, line_width, color } => {
                assert_eq!(*center, Point::new(500.0, 500.0));
                assert_eq!(*radius, 16.0);
                assert_eq!(*line_width, 2.0);
                assert_eq!(color, RED_INK_COLOR);
            }
            other => panic!("unexpected op: {other:?}"),
        }
        match &ops[1] {
            DrawOp::Text { text, font_size, bold, color, .. } => {
                assert_eq!(text, "4.5");
                assert_eq!(*font_size, 15.0);
                assert!(*bold);
                assert_eq!(color, RED_INK_COLOR);
            }
            other => panic!("unexpected op: {other:?}"),
        }

        let empty_comment = AnnotationStamp {
            kind: StampType::TextComment,
            x: 0.1,
            y: 0.2,
            score: None,
            text: Some(String::new()),
            color: None,
        };
        assert!(draw_stamp_ops(&empty_comment, 1000.0, 1000.0, &|_, _, _| 0.0).is_empty());
        let no_comment = AnnotationStamp {
            kind: StampType::TextComment,
            x: 0.1,
            y: 0.2,
            score: None,
            text: None,
            color: None,
        };
        assert!(draw_stamp_ops(&no_comment, 1000.0, 1000.0, &|_, _, _| 0.0).is_empty());
    }

    /* ---------------------- serde 契约（camelCase） ---------------------- */

    #[test]
    fn serde_shapes_match_ts_contract() {
        // OMR 结果
        let mut matrix = blank_paper(200, 40);
        fill_option(&mut matrix, 1, 4, 35);
        let omr = detect_bubble_marks(&matrix, &OmrEngineOptions::default());
        let ov = serde_json::to_value(&omr).unwrap();
        assert_eq!(ov["recognizedAnswer"], "B");
        assert_eq!(ov["isBlank"], false);
        assert!(ov["questionNo"].is_string());
        assert!(ov["options"][1]["fillRatio"].is_number());
        assert_eq!(ov["options"][1]["isFilled"], true);
        assert_eq!(ov["options"][1]["option"], "B");

        // 整卷结果与题区
        let sheet = mock_sheet();
        let sv = serde_json::to_value(&sheet).unwrap();
        assert_eq!(sv["sheetId"], "sheet-001");
        assert_eq!(sv["totalScore"], 85.0);
        assert_eq!(sv["maxScore"], 100.0);
        assert_eq!(sv["questions"][0]["questionNo"], "1");
        assert_eq!(sv["questions"][0]["type"], "objective");
        assert_eq!(sv["questions"][0]["awardedScore"], 5.0);
        assert_eq!(sv["questions"][2]["status"], "partial");
        assert_eq!(sv["questions"][2]["type"], "subjective");

        let region = SheetRegion {
            id: "r-1".to_string(),
            question_no: "1".to_string(),
            title: "第1题".to_string(),
            kind: SheetQuestionType::Objective,
            full_score: 5.0,
            rect: NormalizedRect {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.4,
            },
            standard_answer: Some("B".to_string()),
            option_count: Some(4),
            rubric: None,
        };
        let rv = serde_json::to_value(&region).unwrap();
        assert_eq!(rv["questionNo"], "1");
        assert_eq!(rv["fullScore"], 5.0);
        assert_eq!(rv["standardAnswer"], "B");
        assert_eq!(rv["optionCount"], 4);
        assert_eq!(rv["type"], "objective");
        assert!(rv.get("rubric").is_none());
        let back: SheetRegion = serde_json::from_value(rv).unwrap();
        assert_eq!(back, region);

        // 批注印章
        let stamps = generate_stamps_for_sheet(&sheet);
        let stv = serde_json::to_value(&stamps[0]).unwrap();
        assert_eq!(stv["type"], "total_badge");
        assert_eq!(stv["text"], "85分");
        let checkmark = stamps
            .iter()
            .find(|s| s.kind == StampType::Checkmark)
            .unwrap();
        let cv = serde_json::to_value(checkmark).unwrap();
        assert_eq!(cv["type"], "checkmark");
        assert!(cv.get("text").is_none());

        // 灰度统计
        let gs = GrayStats {
            mean: 128.0,
            std_dev: 12.5,
            samples: 100,
        };
        let gv = serde_json::to_value(gs).unwrap();
        assert_eq!(gv["mean"], 128.0);
        assert_eq!(gv["stdDev"], 12.5);
        assert_eq!(gv["samples"], 100);
        let gback: GrayStats = serde_json::from_value(gv).unwrap();
        assert_eq!(gback, gs);

        // 判定结果低序列化
        assert_eq!(
            serde_json::to_value(BlankVerdict::Unknown).unwrap(),
            serde_json::json!("unknown")
        );
        assert_eq!(
            serde_json::to_value(BlankVerdict::Blank).unwrap(),
            serde_json::json!("blank")
        );
    }
}
