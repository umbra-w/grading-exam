//! 图片质量闸门（纯逻辑）—— Electron 版 `src/main/page/quality.ts` 的移植。
//!
//! 解决一个很具体的浪费：**图看不清的时候，模型不会说"我看不清"，
//! 它会编一个分**。而且我们付了钱。
//!
//! 闸门有两个作用，缺一不可：
//!   1. 把"根本不该送去评分的图"拦在 API 调用之前——省钱，且不产生假分
//!   2. 把"勉强能看但不可靠的图"标记出来，结果走复核队列而不是自动填分
//!
//! ── 为什么尺寸判定必须按**逻辑像素**而不是截图像素 ────────────────────
//!
//! 高 DPI 屏上截图的实际像素会翻倍甚至三倍（2 倍屏 → 像素数 4 倍）。
//! 若直接拿像素数判定，一个只有 300 逻辑像素宽、老师肉眼都嫌小的
//! 题目区域，会被判成"尺寸充足"，然后送去评分。这是本模块最容易
//! 写错的一处，所以 [`QualityInput::device_pixel_ratio`] 是**必填字段**而不是可选。
//!
//! ── 关于 OCR：本版本**没有接入 OCR** ────────────────────────────────────
//!
//! 学生答案由视觉模型直接从截图读取（`gradeQuestion` 的 images 参数），
//! `answerText` 留空。这个闸门因此替代了 OCR 质量检测的生态位：
//! 与其"识别失败再报错"，不如**在送图之前就判断这张图能不能看清**。
//!
//! 将来真接入 OCR 时，这里应当只增加一条 `checks.ocr`，
//! 而不是把判定逻辑搬去 OCR 侧——否则口径会分叉成两处。
//!
//! ── 阈值是未标定的经验值 ────────────────────────────────────────────────
//!
//! 与 `0.75` 置信度阈值同性质：**未经真实平台截图样本标定**
//! （BLOCKERS.md 的教师资源与平台账号依赖）。改阈值请只改这里的常量，
//! 不要在调用方另写一套。

use serde::{Deserialize, Serialize};

use crate::model::GradeResult;

/// 题目区域的长边至少要有这么多**逻辑**像素，否则文字必然不可辨
pub const MIN_LONGEST_EDGE: f64 = 400.0;

/// 低于此值判 `marginal`（能看但不可靠，建议复核）
pub const MARGINAL_LONGEST_EDGE: f64 = 560.0;

/// 长宽比超过这个值怀疑拾取框选歪了（题目区域不会这么细长）
pub const MAX_ASPECT_RATIO: f64 = 12.0;

/// 压缩后字节数 / 像素数 低于此值，怀疑截图几乎全是空白。
///
/// 依据：PNG 对均匀色块压缩率极高。一张 1200×500 的正常题目截图
/// （有文字、有线条）通常在几十到几百 KB；而同样尺寸的纯白/纯色图
/// 会压到几 KB。所以"像素多而字节少"是强信号。
///
/// ⚠ 这是**启发式**，不是像素级空白检测。真要做准确判定得解码位图，
/// 代价大且本模块必须保持纯函数。启发式的失败方向是"多送一次评分"，
/// 可以接受；反过来（把正常图误判成空白）才是问题，所以阈值取得很保守。
pub const MIN_BYTES_PER_PIXEL: f64 = 0.02;

/// 图片质量的六档判定。序列化成 TS 的字符串字面量（`too_small` 等）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityVerdict {
    Ok,
    /// 逻辑尺寸不足，文字不可辨——**不该送去评分**
    TooSmall,
    /// 截图几乎空白
    MostlyBlank,
    /// 长宽比异常，多半拾取框选歪了
    AspectSuspect,
    /// 能看但偏小，可评分但建议复核
    Marginal,
    /// 拿不到尺寸信息，无从判断——按"必须复核"处理
    Insufficient,
}

impl QualityVerdict {
    /// 与 TS 字符串字面量一致的取值。
    pub fn as_str(self) -> &'static str {
        match self {
            QualityVerdict::Ok => "ok",
            QualityVerdict::TooSmall => "too_small",
            QualityVerdict::MostlyBlank => "mostly_blank",
            QualityVerdict::AspectSuspect => "aspect_suspect",
            QualityVerdict::Marginal => "marginal",
            QualityVerdict::Insufficient => "insufficient",
        }
    }
}

/// 哪些判定必须人工复核（不可自动采信）。
///
/// ⚠ 这是**唯一真源**：[`classify_image_quality`] 用它算 `must_review`，
/// [`grade_yield`] 也用它决定"要不要拒绝给分"。
///
/// 为什么不复用报告里的 `must_review` 字段：那两个字段由不同代码路径产生，
/// 可能不同步（测试里就构造出过 verdict=`too_small` 而 must_review=false
/// 的矛盾对象）。此时若下游信任字段，看不清的卷子就会被放行——
/// 正是这个闸门要防的事。所以下游一律从 verdict 自己算。
pub const MUST_REVIEW_VERDICTS: &[QualityVerdict] = &[
    QualityVerdict::TooSmall,
    QualityVerdict::MostlyBlank,
    QualityVerdict::AspectSuspect,
    QualityVerdict::Insufficient,
];

/// `MUST_REVIEW_VERDICTS.has(verdict)`。
pub fn must_review_verdict(verdict: QualityVerdict) -> bool {
    MUST_REVIEW_VERDICTS.contains(&verdict)
}

/// 每项检查的三态：通过 / 不通过 / **没测**（绝不把"没测"混进"通过"）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Pass,
    Fail,
    NotMeasured,
}

impl CheckState {
    /// 与 TS 字符串字面量一致的取值。
    pub fn as_str(self) -> &'static str {
        match self {
            CheckState::Pass => "pass",
            CheckState::Fail => "fail",
            CheckState::NotMeasured => "not_measured",
        }
    }
}

/// 三项检查各自的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityChecks {
    pub size: CheckState,
    pub blank: CheckState,
    pub aspect: CheckState,
}

/// 闸门的输入。`None` 对应 TS 的 `null` / 未提供。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityInput {
    /// 截图实际像素宽；`None` = 拿不到
    pub width: Option<f64>,
    /// 截图实际像素高；`None` = 拿不到
    pub height: Option<f64>,
    /// 截图时的设备像素比。必填——见文件头"为什么必须按逻辑像素判定"
    pub device_pixel_ratio: f64,
    /// 编码后的字节数。不给则跳过空白判定（不猜）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoded_bytes: Option<f64>,
}

/// 图片质量报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityReport {
    pub verdict: QualityVerdict,
    /// 必须复核才能采信（不可自动填分）
    pub must_review: bool,
    /// 建议复核（含 must_review 的情况）
    pub should_review: bool,
    /// 归一化后的 DPR（非法值按 1 处理）
    pub device_pixel_ratio: f64,
    /// 逻辑像素尺寸；拿不到时为 `None`
    pub effective_width: Option<f64>,
    pub effective_height: Option<f64>,
    /// 实际截图长边（像素）
    pub longest_edge: Option<f64>,
    pub checks: QualityChecks,
    /// 判定依据，逐条可读
    pub reasons: Vec<String>,
    /// 处置建议——要指向"怎么办"，不是复述"哪里坏了"
    pub advice: Vec<String>,
}

/// PNG 的 IHDR 里读出的尺寸（无符号 32 位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PngSize {
    pub width: u32,
    pub height: u32,
}

/// 从 PNG 字节流里读尺寸。
///
/// 只读 IHDR，不解码位图：本模块必须保持纯函数、零依赖。
/// 不是合法 PNG、或数据不够长，一律返回 `None` —— **不猜尺寸**。
/// 猜出来的尺寸会让后续判定基于一个编造的数字，比直接拒判更危险。
pub fn parse_png_size(bytes: &[u8]) -> Option<PngSize> {
    if bytes.len() < 24 {
        return None;
    }
    const SIG: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes[..8] != SIG {
        return None;
    }
    // 偏移 12 起是 chunk 类型，必须是 'IHDR'
    if &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    Some(PngSize { width, height })
}

/* ------------------------------------------------- 与 JS 数值语义对齐的小工具 */

/// JS `Math.round` 的等价实现：取最接近的整数，恰好一半时向 +∞ 取
/// （`Math.round(-0.5)` 是 `-0`，`Math.round(2.5)` 是 `3`）。
///
/// 不能直接用 `f64::round`：它在负数的一半处远离零（`(-0.5).round()` 是 `-1`），
/// 与 JS 差 1。逻辑尺寸虽然恒为正，但 `encodedBytes / 1024` 可能为负。
fn js_round(x: f64) -> f64 {
    let f = x.floor();
    if x - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
}

/// JS `Number.prototype.toFixed(digits)` 的等价实现：对**二进制精确值**
/// 四舍五入，恰好一半时进位（`(13.25).toFixed(1)` 是 `"13.3"`）。
///
/// 不能直接用 `format!("{:.1}", x)`：Rust 在恰好一半时取偶（`13.25` → `"13.2"`），
/// 而长宽比正好可能是 `530 / 40` 这种精确的二进制分数。
fn js_to_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    // JS 对 `-0` 输出 `0.00`（`-0 < 0` 为假），对 `-0.00004` 输出 `-0.0000`：
    // 先取绝对值处理，最后再补负号
    let neg = x < 0.0;
    let x = x.abs();
    // |x| ≥ 1e21 时 JS 改用指数形式的 `String(x)`，这里不再模拟：
    // 字节数/像素与长宽比的量级远够不着
    if x >= 1e21 {
        return if neg { format!("-{x}") } else { format!("{x}") };
    }
    // 多取 30 位小数来判断"第 digits+1 位起是否 ≥ 5"：二进制精确值与
    // "恰好一半"的差别最晚出现在第 21 位小数处，30 位足够分辨
    let s = format!("{:.*}", digits + 30, x);
    let (int_part, frac) = s.split_once('.').unwrap_or((s.as_str(), ""));
    let round_up = frac.as_bytes().get(digits).is_some_and(|b| *b >= b'5');
    // 最多 21 位整数 + digits 位小数，远在 u128 范围内
    let mut n: u128 = format!("{int_part}{}", &frac[..digits.min(frac.len())])
        .parse()
        .unwrap_or(u128::MAX);
    if round_up {
        n = n.saturating_add(1);
    }
    let sign = if neg { "-" } else { "" };
    if digits == 0 {
        return format!("{sign}{n}");
    }
    let pow = 10u128.pow(digits as u32);
    format!("{sign}{}.{:0width$}", n / pow, n % pow, width = digits)
}

/// JS 把数字写进模板字符串时的样子（`String(x)`）：整数不带小数点，`-0` 写作 `0`。
///
/// Rust 的 `{}` 对 `-0.0` 会输出 `-0`。指数形式的边界（≥ 1e21）与本模块的数值量级无关，未处理。
fn js_num(x: f64) -> String {
    if x == 0.0 {
        return "0".to_string();
    }
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    format!("{x}")
}

/// 把非法的 DPR 归一成 1——不让它把整条判定链带偏
fn normalize_dpr(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        1.0
    } else {
        raw
    }
}

/* ----------------------------------------------------------------- 质量判定 */

/// 判断一张截图能不能看清，给出六档判定、逐条依据与处置建议。
pub fn classify_image_quality(input: &QualityInput) -> QualityReport {
    let dpr = normalize_dpr(input.device_pixel_ratio);
    let mut reasons: Vec<String> = Vec::new();
    let mut advice: Vec<String> = Vec::new();

    // 与 TS 的 hasSize 一致：宽高都必须是有限正数，缺一个都算"拿不到尺寸"
    let size = match (input.width, input.height) {
        (Some(w), Some(h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => Some((w, h)),
        _ => None,
    };

    let Some((width, height)) = size else {
        /*
         * 拿不到尺寸 → `insufficient`，**必须复核**。
         *
         * 关键纪律（§6.3 同源）：「没测过」不等于「测过且通过」。
         * 如果这里放行，闸门就变成了"测不出来时一律通过"，
         * 那比没有闸门更糟——它会给出一个"已检查"的假象。
         */
        reasons.push("拿不到截图尺寸，无法判断题目区域是否清晰".to_string());
        advice.push("检查题目区域拾取是否仍然有效（页面可能已跳转或改版），重新拾取后再试。".to_string());
        return QualityReport {
            verdict: QualityVerdict::Insufficient,
            must_review: true,
            should_review: true,
            device_pixel_ratio: dpr,
            effective_width: None,
            effective_height: None,
            longest_edge: None,
            checks: QualityChecks {
                size: CheckState::NotMeasured,
                blank: CheckState::NotMeasured,
                aspect: CheckState::NotMeasured,
            },
            reasons,
            advice,
        };
    };

    let effective_width = js_round(width / dpr);
    let effective_height = js_round(height / dpr);
    let longest_edge = width.max(height);
    let effective_longest = effective_width.max(effective_height);
    let aspect = width.max(height) / width.min(height);

    // ── 1) 尺寸：按逻辑像素判，不是截图像素
    let size_fail = effective_longest < MIN_LONGEST_EDGE;
    let size_state = if size_fail { CheckState::Fail } else { CheckState::Pass };
    if size_fail {
        reasons.push(format!(
            "题目区域逻辑尺寸仅 {}×{}（长边 {}，下限 {}），文字无法辨认",
            js_num(effective_width),
            js_num(effective_height),
            js_num(effective_longest),
            js_num(MIN_LONGEST_EDGE)
        ));
        advice.push(
            "框选时把整个题干与作答区域都包含进去；若平台本身缩放太小，先在页面上放大再拾取。".to_string(),
        );
    }

    // ── 2) 空白：只在给了字节数时才判
    let mut blank_state = CheckState::NotMeasured;
    if let Some(encoded_bytes) = input.encoded_bytes.filter(|b| b.is_finite()) {
        let bytes_per_pixel = encoded_bytes / (width * height);
        if bytes_per_pixel < MIN_BYTES_PER_PIXEL {
            blank_state = CheckState::Fail;
            reasons.push(format!(
                "截图压缩后仅 {} KB（{} 字节/像素，低于 {}），内容几乎为空白",
                js_num(js_round(encoded_bytes / 1024.0)),
                js_to_fixed(bytes_per_pixel, 4),
                js_num(MIN_BYTES_PER_PIXEL)
            ));
            advice.push(
                "确认页面已加载完成、题目区域不是空白占位；必要时滚动到题目可见位置后再截图。".to_string(),
            );
        } else {
            blank_state = CheckState::Pass;
        }
    }

    // ── 3) 长宽比：拾取框选歪了的强信号
    let aspect_fail = aspect > MAX_ASPECT_RATIO;
    let aspect_state = if aspect_fail { CheckState::Fail } else { CheckState::Pass };
    if aspect_fail {
        reasons.push(format!(
            "长宽比 {}:1 异常（上限 {}:1），多半框选偏了",
            js_to_fixed(aspect, 1),
            js_num(MAX_ASPECT_RATIO)
        ));
        advice.push("重新拾取题目区域，确保框选的是完整题目而不是一条边或一行。".to_string());
    }

    /*
     * 判定优先级：**先报更根本的问题**。
     *
     * 一条 120×20 的框同时"太小"和"太细长"，但真正的原因是图太小——
     * 若报 aspect_suspect，人会去修长宽比，而问题根本不在那。
     * 所以 too_small 优先于 aspect_suspect。
     */
    let verdict = if size_state == CheckState::Fail {
        QualityVerdict::TooSmall
    } else if blank_state == CheckState::Fail {
        QualityVerdict::MostlyBlank
    } else if aspect_state == CheckState::Fail {
        QualityVerdict::AspectSuspect
    } else if effective_longest < MARGINAL_LONGEST_EDGE {
        reasons.push(format!(
            "尺寸偏小（长边 {}，建议 {} 以上），可以评分但结果不够可靠",
            js_num(effective_longest),
            js_num(MARGINAL_LONGEST_EDGE)
        ));
        // 刻意给的建议与上面"太小"不同：这里是"可以继续但要盯着"，不是"别送"
        advice.push("可以继续评分，但建议把这份放进复核队列再看一眼，不要直接采信。".to_string());
        QualityVerdict::Marginal
    } else {
        QualityVerdict::Ok
    };

    let must_review = must_review_verdict(verdict);

    QualityReport {
        verdict,
        must_review,
        // should_review 覆盖 must_review：强制复核的必然也"建议复核"（单调性）
        should_review: must_review || verdict == QualityVerdict::Marginal,
        device_pixel_ratio: dpr,
        effective_width: Some(effective_width),
        effective_height: Some(effective_height),
        longest_edge: Some(longest_edge),
        checks: QualityChecks {
            size: size_state,
            blank: blank_state,
            aspect: aspect_state,
        },
        reasons,
        advice,
    }
}

/// 给日志/界面用的一句话摘要
pub fn describe_quality(r: &QualityReport) -> String {
    if r.verdict == QualityVerdict::Ok {
        return "图片质量检查通过".to_string();
    }
    let head = r.reasons.first().map(String::as_str).unwrap_or("未通过");
    let grade = if r.must_review { "不合格（必须复核）" } else { "偏低" };
    format!("图片质量{grade}：{head}")
}

/* ══════════════════════════════════════════════════════════════════════════
 *  闸门 → 评分结果
 * ══════════════════════════════════════════════════════════════════════════
 *
 * 为什么需要这一层，而不是让适配器自己判断"图坏了该怎么办"：
 *
 * 下游的复核队列（`ai/review.ts`）只接受评分结果，
 * 它的 `poor_image` 理由由 `ReviewSignals.poorImage` 驱动
 * ——两者**早就存在**，只是此前没有东西去产生它们。
 * 所以闸门的正确接法不是"新增一种状态机动作"（那要动已冻结的
 * 状态机契约），而是**产出一份显式的"不可评分"结果**，让它
 * 顺着已有的复核管道走。
 *
 * 这段映射决定"看不清楚的卷子会不会被静默打 0 分"，属于 §6.1 那类
 * 静默失败的高危处，因此必须留在纯模块里可测，不能写在适配器里。
 *
 * TS 版为避免与 client/ensemble 循环依赖，另外声明了一个只读子集
 * `GradeLike`；Rust 版没有这个问题，直接复用 `model::GradeResult`。
 */

/// [`grade_yield`] 的产物：最终采信的结果 + 两条给日志与统计用的标记。
#[derive(Debug, Clone)]
pub struct GradeYield {
    /// 最终应被采信的结果
    pub result: GradeResult,
    /// 是否应作为"图片质量差"入复核队列（清单：must_review 的那几档）
    pub poor_image: bool,
    /// 本次评分调用本不该发生（图不可用）。仅用于日志与统计
    pub blocked_api_call: bool,
}

/// 把"不可评分的图片"变成一份显式结果。
///
/// 关键取舍：**不假装做过评分**。
/// `hit_points` / `missed_points` 一律为空数组，而不是编造几个要点——
/// 界面若显示"命中了某点"，就等于捏造了评分过程，比给 0 分更糟。
/// `comment` 里必须带上处置建议，因为老师需要的是"怎么办"。
///
/// - `paper_id`：卷子标识（卷子指纹）。写进 comment 便于从日志直接定位是哪一份
/// - `full_score`：满分。入复核队列入队时要快照满分，避免之后取不到
/// - `prompt_hash`：提示词集合指纹。这里刻意没有任何默认值——
///   传空的指纹等于让这条记录无法归因
pub fn ungradable_result(
    report: &QualityReport,
    paper_id: &str,
    full_score: f64,
    prompt_hash: &str,
) -> GradeResult {
    // 没有具体原因/建议时也要给出可读说明，不留空评论
    let reasons: Vec<String> = if report.reasons.is_empty() {
        vec!["图片质量检查未通过（未给出具体原因）".to_string()]
    } else {
        report.reasons.clone()
    };
    let advice: Vec<String> = if report.advice.is_empty() {
        vec!["请重新拾取题目区域后重试。".to_string()]
    } else {
        report.advice.clone()
    };
    GradeResult {
        // 0 分不是"学生得了 0 分"，而是"这份卷子没有被评分"。
        // 两者在数据上无法区分，所以必须靠 review_requested + confidence 0
        // + warnings 三者共同表达，缺一个就会被误读成真实得分。
        score: 0.0,
        comment: format!(
            "未评分（{paper_id}，满分 {}）：{}。建议：{}",
            js_num(full_score),
            reasons.join("；"),
            advice.join("；")
        ),
        hit_points: Vec::new(),
        missed_points: Vec::new(),
        confidence: 0.0,
        review_requested: true,
        warnings: reasons,
        // ⚠ 提示词版本与哈希必须是真的：入复核队列的结果要可回溯。
        prompt_version: crate::services::ai::PROMPT_VERSION.to_string(),
        prompt_hash: prompt_hash.to_string(),
        ungradable: Some(true),
        ..GradeResult::default()
    }
}

/// 闸门与评分结果的汇合点。
///
/// - `report`：质量报告
/// - `grade`：真实评分结果（`blocked_api_call` 路径下为 `None`）
/// - `paper_id`：卷子标识，写进不可评分结果的说明里
/// - `full_score`：满分
/// - `prompt_hash`：提示词集合指纹
pub fn grade_yield(
    report: &QualityReport,
    grade: Option<&GradeResult>,
    paper_id: &str,
    full_score: f64,
    prompt_hash: &str,
) -> GradeYield {
    /*
     * 只有 `must_review` 那几档才拒绝给分。
     *
     * `marginal`（尺寸偏小但能看）刻意**不**拒绝：它的问题是"不够可靠"，
     * 不是"看不清"，处置是"仍输出模型分但要求复核"。
     * 把两者合并会损失一个有价值的区分——前者可以自信地报分，
     * 后者必须拒绝报分，混在一起就只能按最保守的那个来。
     */
    // 从 verdict 自己算，不用 report.must_review —— 见 MUST_REVIEW_VERDICTS 的注释
    let unusable = must_review_verdict(report.verdict);

    if unusable {
        return GradeYield {
            result: ungradable_result(report, paper_id, full_score, prompt_hash),
            poor_image: true,
            blocked_api_call: true,
        };
    }

    let Some(grade) = grade else {
        /*
         * 不该出现的组合：图合格却没有评分结果。
         *
         * 不能静默返回一个假分（那是最坏的选择），也不能让整轮阅卷中止
         * （TS 版在这里返回结果而不抛异常，Rust 版同理）。
         * 如实报成"需要复核的 0 分"——与图不可用的处置一致，
         * 因为对老师来说"这份没评上，请看"这个信息本身就是准确的。
         */
        let mut patched = report.clone();
        patched
            .reasons
            .push("评分流程未产出结果（图质量合格，问题在评分环节）".to_string());
        patched
            .advice
            .push("检查 AI 配置与网络；持续出现请看日志中的错误码。".to_string());
        return GradeYield {
            result: ungradable_result(&patched, paper_id, full_score, prompt_hash),
            poor_image: true,
            blocked_api_call: true,
        };
    };

    GradeYield {
        result: grade.clone(),
        poor_image: false,
        blocked_api_call: false,
    }
}

/* ─────────────────────────── 空白卷检测（照片导入路径） ─────────────────────────── */

/*
 * 空白卷判定已移至 `src/shared/blank-paper.ts` —— 渲染层的批量导入面板
 * 也要用同一套规则，判定必须只有一份实现（阈值漂移是最隐蔽的回归）。
 * 这里 re-export 保持既有引用（评分闸门、30 项单测）不变。
 */
pub use crate::core::blank::{
    classify_blank_paper, BlankVerdict, GrayStats, BLANK_STDDEV_MAX,
};
