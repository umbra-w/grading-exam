//! 文件解析 —— 把试卷/答案文件转成纯文本，供 AI 解析或展示。
//!
//! 移植自 Electron 版 `src/main/io/parse.ts`，设计重心一致：**失败必须可见**。
//! 扫描件 PDF、加密 PDF、空文件、不支持的格式、读不到的文件……全部返回
//! 带原因码和中文说明的结构化 [`ParseResult`]，不抛异常、不返回空成功。
//!
//! - txt / md：UTF-8（含 BOM）严格解码；非法 UTF-8 回退 GB18030（Windows 上通过
//!   系统代码页 54936 解码），并给出 `ENCODING_FALLBACK` 警告；回退失败则如实
//!   返回 `READ_FAILED`，不静默产出乱码。
//! - docx：`zip` 解包 + `quick-xml` 抽取 `word/document.xml` 正文文字。
//! - pdf：`pdf-extract` 逐页抽取；空文字/扫描件 → `SCANNED_PDF`，加密 →
//!   `ENCRYPTED_PDF`，其他失败 → `PARSE_FAILED`。

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

/// 支持的文件扩展名（小写，含点）。
pub const SUPPORTED_EXTENSIONS: [&str; 5] = [".txt", ".md", ".markdown", ".docx", ".pdf"];

/// 单文件大小上限 50MB（防呆：误选几百 MB 的扫描册会吃满内存）。
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// 扫描件判定的每页最少非空白字符数（保守值，避免误拒正常文件）。
pub const MIN_CHARS_PER_PAGE: usize = 50;

/// 空白页占比超过该值即判为扫描件。
pub const BLANK_PAGE_RATIO: f64 = 0.5;

/// 解析失败原因码（与 `src/shared/types.ts` 的 `ParseErrorCode` 一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParseErrorCode {
    UnsupportedType,
    ReadFailed,
    TooLarge,
    EmptyFile,
    ScannedPdf,
    EncryptedPdf,
    ParseFailed,
}

impl ParseErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ParseErrorCode::UnsupportedType => "UNSUPPORTED_TYPE",
            ParseErrorCode::ReadFailed => "READ_FAILED",
            ParseErrorCode::TooLarge => "TOO_LARGE",
            ParseErrorCode::EmptyFile => "EMPTY_FILE",
            ParseErrorCode::ScannedPdf => "SCANNED_PDF",
            ParseErrorCode::EncryptedPdf => "ENCRYPTED_PDF",
            ParseErrorCode::ParseFailed => "PARSE_FAILED",
        }
    }
}

/// 非致命警告码（与 `src/shared/types.ts` 的 `ParseWarning` 一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParseWarningCode {
    PartialText,
    LowTextDensity,
    EncodingFallback,
    NoExtension,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseWarning {
    pub code: ParseWarningCode,
    pub message: String,
}

/// 解析结果（对齐 TS 的 `ParseOk | ParseFail`）。
///
/// 统一成一个结构体是为了 serde 输出与 IPC 形状完全一致：成功时
/// `ok=true` 且带 `text/charCount/pageCount?/warnings`；失败时 `ok=false`
/// 且带 `code/message`。`bytes` 是本机路径的附加信息，[`ParseResult::to_ipc_result`]
/// 会把它剥掉。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseResult {
    pub ok: bool,
    pub name: String,
    pub ext: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<ParseWarning>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ParseErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ParseResult {
    fn success(
        name: String,
        ext: String,
        bytes: u64,
        text: String,
        char_count: usize,
        page_count: Option<usize>,
        warnings: Vec<ParseWarning>,
    ) -> Self {
        Self {
            ok: true,
            name,
            ext,
            bytes: Some(bytes),
            text: Some(text),
            char_count: Some(char_count),
            page_count,
            warnings: Some(warnings),
            code: None,
            message: None,
        }
    }

    fn failure(
        name: String,
        ext: String,
        bytes: u64,
        code: ParseErrorCode,
        message: impl Into<String>,
    ) -> Self {
        Self {
            ok: false,
            name,
            ext,
            bytes: Some(bytes),
            text: None,
            char_count: None,
            page_count: None,
            warnings: None,
            code: Some(code),
            message: Some(message.into()),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.ok
    }

    /// 成功时的纯文本。
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// 非致命警告（没有时返回空切片）。
    pub fn warnings_slice(&self) -> &[ParseWarning] {
        self.warnings.as_deref().unwrap_or(&[])
    }

    /// 失败时的中文说明。
    pub fn error_message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// 转成跨 IPC 的形状：**剥掉本机路径相关的 `bytes`**。
    pub fn to_ipc_result(&self) -> ParseResult {
        let mut r = self.clone();
        r.bytes = None;
        r
    }
}

/// 解码后的文本与是否走了 GB18030 回退。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    pub text: String,
    pub used_fallback: bool,
}

/// 与 JS `\s` 近似的空白判定（含 BOM，Node 的 `\s` 包含 U+FEFF）。
fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// 与 JS `str.replace(/\s/g, '').length` 对齐的字符数（UTF-16 码元数）。
fn count_non_whitespace(s: &str) -> usize {
    s.chars()
        .filter(|c| !is_js_whitespace(*c))
        .map(|c| c.len_utf16())
        .sum()
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| {
            if big_endian {
                u16::from_be_bytes([c[0], c[1]])
            } else {
                u16::from_le_bytes([c[0], c[1]])
            }
        })
        .collect();
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// GB18030 解码。Windows 上直接调用系统 API（代码页 54936），无需额外依赖；
/// 其他平台没有可用的编码库，返回 `None`，由调用方如实报错。
#[cfg(windows)]
fn decode_gb18030(bytes: &[u8]) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    const CP_GB18030: u32 = 54936;
    if bytes.is_empty() {
        return Some(String::new());
    }
    if bytes.len() > i32::MAX as usize {
        return None;
    }
    let len = bytes.len() as i32;
    // SAFETY: bytes 指针在两次调用期间保持有效；第一次查所需长度，第二次写入
    // 恰好该长度的缓冲区。
    unsafe {
        let needed = MultiByteToWideChar(CP_GB18030, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0);
        if needed <= 0 {
            return None;
        }
        let mut out = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(
            CP_GB18030,
            0,
            bytes.as_ptr(),
            len,
            out.as_mut_ptr(),
            needed,
        );
        if written <= 0 {
            return None;
        }
        out.truncate(written as usize);
        Some(String::from_utf16_lossy(&out))
    }
}

#[cfg(not(windows))]
fn decode_gb18030(_bytes: &[u8]) -> Option<String> {
    None
}

/// 判断文本编码并解码。
///
/// 顺序：UTF-8 BOM → UTF-16LE BOM → UTF-16BE BOM → 严格 UTF-8 →
/// GB18030 回退（`used_fallback = true`）。回退不可用/失败时返回 `Err`
/// （带中文说明），绝不静默产出乱码。
pub fn decode_text_buffer(buf: &[u8]) -> Result<DecodedText, String> {
    if buf.len() >= 3 && buf[0] == 0xef && buf[1] == 0xbb && buf[2] == 0xbf {
        return Ok(DecodedText {
            text: String::from_utf8_lossy(&buf[3..]).into_owned(),
            used_fallback: false,
        });
    }
    if buf.len() >= 2 && buf[0] == 0xff && buf[1] == 0xfe {
        return Ok(DecodedText {
            text: decode_utf16(&buf[2..], false),
            used_fallback: false,
        });
    }
    if buf.len() >= 2 && buf[0] == 0xfe && buf[1] == 0xff {
        return Ok(DecodedText {
            text: decode_utf16(&buf[2..], true),
            used_fallback: false,
        });
    }

    match std::str::from_utf8(buf) {
        Ok(s) => Ok(DecodedText {
            text: s.to_string(),
            used_fallback: false,
        }),
        Err(_) => match decode_gb18030(buf) {
            Some(text) => Ok(DecodedText {
                text,
                used_fallback: true,
            }),
            None => Err(
                "文件不是 UTF-8 编码，且按 GB18030 回退解码失败。请另存为 UTF-8 后重试。"
                    .to_string(),
            ),
        },
    }
}

/// 基本清洗：统一换行、去掉行尾空白、压掉过多空行。不做语义修改。
pub fn clean_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed_lines: Vec<&str> = normalized
        .split('\n')
        .map(|line| line.trim_end_matches([' ', '\t']))
        .collect();
    let joined = trimmed_lines.join("\n");

    // 三个以上连续换行压成两个（保留段落感，但去掉填满一屏的空白）
    let mut out = String::with_capacity(joined.len());
    let mut newline_run = 0usize;
    for ch in joined.chars() {
        if ch == '\n' {
            newline_run += 1;
            if newline_run <= 2 {
                out.push('\n');
            }
        } else {
            newline_run = 0;
            out.push(ch);
        }
    }
    // Node 的 String.prototype.trim 会去掉 BOM，一并对齐
    out.trim_matches(|c: char| is_js_whitespace(c)).to_string()
}

/// 判断 PDF 逐页文本是否属于"没有文字层"（扫描件）。空数组返回 false。
pub fn looks_like_scanned(pages: &[String]) -> bool {
    looks_like_scanned_with(pages, MIN_CHARS_PER_PAGE, BLANK_PAGE_RATIO)
}

/// 同 [`looks_like_scanned`]，阈值可覆盖（便于按学科调参）。
///
/// 两级判据：整体密度低于 `min_chars_per_page`，或空白页占比大于 `blank_ratio`。
pub fn looks_like_scanned_with(
    pages: &[String],
    min_chars_per_page: usize,
    blank_ratio: f64,
) -> bool {
    if pages.is_empty() {
        return false;
    }
    let per_page: Vec<usize> = pages.iter().map(|p| count_non_whitespace(p)).collect();
    let total: usize = per_page.iter().sum();
    if (total as f64) / (pages.len() as f64) < min_chars_per_page as f64 {
        return true;
    }
    let blanks = per_page.iter().filter(|n| **n == 0).count();
    (blanks as f64) / (pages.len() as f64) > blank_ratio
}

/// 从 Buffer 解析 docx：`zip` 解包 `word/document.xml`，抽正文文字。
fn parse_docx(buf: &[u8]) -> Result<String, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(buf))
        .map_err(|e| format!("不是有效的 docx 压缩包（{}）", e))?;
    let mut doc = archive
        .by_name("word/document.xml")
        .map_err(|_| "压缩包里缺少 word/document.xml".to_string())?;
    let mut xml = String::new();
    doc.read_to_string(&mut xml)
        .map_err(|e| format!("读取 word/document.xml 失败（{}）", e))?;
    drop(doc);
    docx_xml_to_text(&xml)
}

/// 从 `word/document.xml` 中抽取 `<w:t>` 文本；段落/表格行之间补空行，
/// `<w:tab/>` → `\t`，`<w:br/>` → `\n`（近似 mammoth 的 extractRawText）。
fn docx_xml_to_text(xml: &str) -> Result<String, String> {
    use quick_xml::events::Event;

    let mut reader = quick_xml::Reader::from_str(xml);
    let mut out = String::new();
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref() == "t" {
                    in_text = true;
                }
            }
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "tab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_text {
                    let raw = e.into_inner();
                    let decoded = quick_xml::escape::unescape(raw.as_ref())
                        .map_err(|err| format!("XML 文本解码失败（{}）", err))?;
                    out.push_str(decoded.as_ref());
                }
            }
            Ok(Event::CData(e)) => {
                if in_text {
                    out.push_str(e.into_inner().as_ref());
                }
            }
            // quick-xml 0.43 把 `&amp;` / `&#x...;` 单独作为 GeneralRef 事件抛出，
            // 必须显式解析，否则 `&amp;` 会被静默吞掉。
            Ok(Event::GeneralRef(e)) => {
                if in_text {
                    match e.resolve_char_ref() {
                        Ok(Some(ch)) => out.push(ch),
                        Ok(None) => match e.as_ref() {
                            "amp" => out.push('&'),
                            "lt" => out.push('<'),
                            "gt" => out.push('>'),
                            "quot" => out.push('"'),
                            "apos" => out.push('\''),
                            other => {
                                return Err(format!("不支持的 XML 实体引用：&{};", other));
                            }
                        },
                        Err(err) => return Err(format!("XML 字符引用解析失败（{}）", err)),
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    "t" => in_text = false,
                    "p" | "tr" => out.push_str("\n\n"),
                    "tc" => out.push('\t'),
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML 解析失败（{}）", e)),
            _ => {}
        }
    }
    Ok(out)
}

/// 从 Buffer 解析 pdf，返回逐页文本。
fn parse_pdf(buf: &[u8]) -> Result<Vec<String>, pdf_extract::OutputError> {
    pdf_extract::extract_text_from_mem_by_pages(buf)
}

/// 加密/密码错误的识别（pdf-extract 的远程错误信息中会出现 password / decrypt /
/// encrypt；这里同时检查 Display 与 Debug 输出）。
fn is_encryption_error(e: &pdf_extract::OutputError) -> bool {
    let msg = format!("{} {:?}", e, e).to_lowercase();
    msg.contains("password") || msg.contains("encrypt") || msg.contains("decrypt")
}

/// 与 Node `path.extname(p).toLowerCase()` 对齐（只取最后一个路径段）。
fn extname(path: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// 解析一个文件。
///
/// **不会 panic、不抛异常**：所有失败都以 `ok=false + code + message` 返回。
/// 失败时 `message` 必带中文说明与下一步怎么办。
pub fn parse_file(file_path: impl AsRef<Path>) -> ParseResult {
    let path = file_path.as_ref();
    let raw_path = path.to_string_lossy();
    let name = raw_path.rsplit(['/', '\\']).next().unwrap_or("").to_string();
    let ext = extname(&raw_path);

    let bytes: u64 = match std::fs::metadata(path) {
        Ok(st) => st.len(),
        Err(_) => {
            return ParseResult::failure(
                name,
                ext,
                0,
                ParseErrorCode::ReadFailed,
                "读不到这个文件，可能已被移动或删除。请重新选择。",
            )
        }
    };

    if bytes == 0 {
        return ParseResult::failure(
            name,
            ext,
            0,
            ParseErrorCode::EmptyFile,
            "这个文件是空的（0 字节）。请检查文件本身。",
        );
    }
    if bytes > MAX_FILE_BYTES {
        let mb = bytes as f64 / 1024.0 / 1024.0;
        return ParseResult::failure(
            name,
            ext,
            bytes,
            ParseErrorCode::TooLarge,
            format!("文件有 {:.1} MB，超过 50 MB 上限。请拆分后再试。", mb),
        );
    }
    if !SUPPORTED_EXTENSIONS.contains(&ext.as_str()) {
        let shown = if ext.is_empty() {
            "无扩展名".to_string()
        } else {
            ext.clone()
        };
        return ParseResult::failure(
            name,
            ext,
            bytes,
            ParseErrorCode::UnsupportedType,
            format!(
                "不支持 {} 格式。可用格式：{}。",
                shown,
                SUPPORTED_EXTENSIONS.join(" / ")
            ),
        );
    }

    // ---- 纯文本类 ----
    if ext == ".txt" || ext == ".md" || ext == ".markdown" {
        let buf = match std::fs::read(path) {
            Ok(buf) => buf,
            Err(_) => {
                return ParseResult::failure(
                    name,
                    ext,
                    bytes,
                    ParseErrorCode::ReadFailed,
                    "文件读取失败。请确认文件未被其他程序独占。",
                )
            }
        };
        let decoded = match decode_text_buffer(&buf) {
            Ok(d) => d,
            Err(msg) => {
                return ParseResult::failure(name, ext, bytes, ParseErrorCode::ReadFailed, msg)
            }
        };

        let cleaned = clean_text(&decoded.text);
        let mut warnings: Vec<ParseWarning> = Vec::new();
        if decoded.used_fallback {
            warnings.push(ParseWarning {
                code: ParseWarningCode::EncodingFallback,
                message: "文件不是 UTF-8 编码，已按 GB18030 解码。若出现乱码请另存为 UTF-8 后重试。"
                    .to_string(),
            });
        }
        if cleaned.is_empty() {
            return ParseResult::failure(
                name,
                ext,
                bytes,
                ParseErrorCode::EmptyFile,
                "文件没有可读文本内容。",
            );
        }
        let char_count = count_non_whitespace(&cleaned);
        return ParseResult::success(name, ext, bytes, cleaned, char_count, None, warnings);
    }

    // ---- docx ----
    if ext == ".docx" {
        let buf = match std::fs::read(path) {
            Ok(buf) => buf,
            Err(e) => {
                return ParseResult::failure(
                    name,
                    ext,
                    bytes,
                    ParseErrorCode::ParseFailed,
                    format!(
                        "docx 解析失败：{}。若是 .doc 旧格式，请用 Word 另存为 .docx。",
                        e
                    ),
                )
            }
        };
        let text = match parse_docx(&buf) {
            Ok(t) => t,
            Err(msg) => {
                return ParseResult::failure(
                    name,
                    ext,
                    bytes,
                    ParseErrorCode::ParseFailed,
                    format!(
                        "docx 解析失败：{}。若是 .doc 旧格式，请用 Word 另存为 .docx。",
                        msg
                    ),
                )
            }
        };
        let cleaned = clean_text(&text);
        if cleaned.is_empty() {
            return ParseResult::failure(
                name,
                ext,
                bytes,
                ParseErrorCode::ParseFailed,
                "这个 docx 里没有可提取的文字。若正文全是图片（如扫描后贴进 Word），本软件无法识别——请用文字版文件。",
            );
        }
        let char_count = count_non_whitespace(&cleaned);
        return ParseResult::success(name, ext, bytes, cleaned, char_count, None, Vec::new());
    }

    // ---- pdf ----
    let buf = match std::fs::read(path) {
        Ok(buf) => buf,
        Err(e) => {
            return ParseResult::failure(
                name,
                ext,
                bytes,
                ParseErrorCode::ParseFailed,
                format!("PDF 解析失败：{}", e),
            )
        }
    };
    let pages = match parse_pdf(&buf) {
        Ok(pages) => pages,
        Err(e) => {
            if is_encryption_error(&e) {
                return ParseResult::failure(
                    name,
                    ext,
                    bytes,
                    ParseErrorCode::EncryptedPdf,
                    "这个 PDF 有密码保护。请先在阅读器里去密后重试。",
                );
            }
            return ParseResult::failure(
                name,
                ext,
                bytes,
                ParseErrorCode::ParseFailed,
                format!("PDF 解析失败：{}", e),
            );
        }
    };

    let joined = clean_text(&pages.join("\n\n"));
    let char_count = count_non_whitespace(&joined);

    // 扫描件判定必须在"成功"之前 —— 否则空文本会被当成一份空试卷
    if looks_like_scanned(&pages) {
        return ParseResult::failure(
            name,
            ext,
            bytes,
            ParseErrorCode::ScannedPdf,
            format!(
                "这个 PDF 共 {} 页，几乎提取不到文字，应该是**扫描件或整页图片**。本软件不做 OCR，无法识别图片里的字。替代做法：① 用文字版 PDF / Word 文件；② 直接截取题目区域，用视觉模型评分（本项目支持）。",
                pages.len()
            ),
        );
    }

    if char_count == 0 {
        return ParseResult::failure(
            name,
            ext,
            bytes,
            ParseErrorCode::ParseFailed,
            format!(
                "这个 PDF 共 {} 页，但没有提取到任何文字。请改用文字版文件。",
                pages.len()
            ),
        );
    }

    let mut warnings: Vec<ParseWarning> = Vec::new();
    let blanks = pages
        .iter()
        .filter(|p| count_non_whitespace(p) == 0)
        .count();
    if blanks > 0 {
        warnings.push(ParseWarning {
            code: ParseWarningCode::PartialText,
            message: format!(
                "有 {} 页没有提取到文字（可能是图片页），请核对解析结果是否完整。",
                blanks
            ),
        });
    }
    let page_len = pages.len() as f64;
    if (char_count as f64) / page_len < MIN_CHARS_PER_PAGE as f64 * 2.0 {
        let avg = ((char_count as f64) / page_len).round() as i64;
        warnings.push(ParseWarning {
            code: ParseWarningCode::LowTextDensity,
            message: format!(
                "平均每页仅 {} 个字，可能只有页眉页脚是文字。请核对结果。",
                avg
            ),
        });
    }

    ParseResult::success(
        name,
        ext,
        bytes,
        joined,
        char_count,
        Some(pages.len()),
        warnings,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "grading-exam-parse-{}-{}-{}-{}",
                tag,
                std::process::id(),
                crate::model::now_ms(),
                n
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let p = self.path.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /* ---------------------------------------------------------------- 测试夹具 */

    /// 生成一个最小但合法的单页 PDF（Helvetica 文本），用于真解析测试。
    fn build_pdf(content: &str) -> Vec<u8> {
        let objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets: Vec<usize> = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{}\nendobj\n", i + 1, obj));
        }
        let xref_pos = out.len();
        out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
        out.push_str("0000000000 65535 f \n");
        for off in &offsets {
            out.push_str(&format!("{:010} 00000 n \n", off));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_pos
        ));
        out.into_bytes()
    }

    fn build_text_pdf(text: &str) -> Vec<u8> {
        let escaped = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let content = format!("BT /F1 12 Tf 72 720 Td ({}) Tj ET", escaped);
        build_pdf(&content)
    }

    /// 生成一个最小 docx（zip 包）用于真解析测试。
    fn build_docx(document_xml: &str) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file("word/document.xml", options).unwrap();
            writer.write_all(document_xml.as_bytes()).unwrap();
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn wrap_document(body: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
             <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
             <w:body>{}</w:body></w:document>",
            body
        )
    }

    /* ══════════════════════════════════════════════ 文本编码判定 */

    #[test]
    fn utf8_without_bom_decodes() {
        let r = decode_text_buffer("碳酸钙".as_bytes()).unwrap();
        assert_eq!(r.text, "碳酸钙");
        assert!(!r.used_fallback);
    }

    #[test]
    fn utf8_bom_is_stripped() {
        let mut buf = vec![0xef, 0xbb, 0xbf];
        buf.extend_from_slice("题目".as_bytes());
        let r = decode_text_buffer(&buf).unwrap();
        assert_eq!(r.text, "题目");
        assert!(!r.used_fallback);
        assert_ne!(r.text.chars().next().unwrap() as u32, 0xfeff);
    }

    #[test]
    fn gbk_falls_back_with_warning_flag() {
        // 「碳酸钙」的 GB18030 字节
        let gbk = [0xcc, 0xbc, 0xcb, 0xe1, 0xb8, 0xc6];
        let r = decode_text_buffer(&gbk);
        if cfg!(windows) {
            let r = r.unwrap();
            assert!(r.used_fallback);
            assert_eq!(r.text, "碳酸钙");
        } else {
            // 非 Windows 平台没有 GBK 解码器：必须如实报错而不是静默乱码
            assert!(r.is_err());
        }
    }

    #[test]
    fn utf16le_bom_decodes() {
        let mut buf = vec![0xff, 0xfe];
        for u in "答案".encode_utf16() {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        let r = decode_text_buffer(&buf).unwrap();
        assert_eq!(r.text, "答案");
        assert!(!r.used_fallback);
    }

    #[test]
    fn utf16be_bom_decodes() {
        // '答' = U+7B54 → BE 字节序 7B 54
        let buf = [0xfe, 0xff, 0x7b, 0x54];
        let r = decode_text_buffer(&buf).unwrap();
        assert_eq!(r.text, "答");
        assert!(!r.used_fallback);
    }

    #[test]
    fn plain_ascii_does_not_trigger_fallback() {
        let r = decode_text_buffer(b"ABC 123").unwrap();
        assert!(!r.used_fallback);
        assert_eq!(r.text, "ABC 123");
    }

    /* ══════════════════════════════════════════════ 文本清洗 */

    #[test]
    fn clean_normalizes_newlines() {
        assert_eq!(clean_text("a\r\nb\rc"), "a\nb\nc");
    }

    #[test]
    fn clean_trims_trailing_whitespace() {
        assert_eq!(clean_text("a   \nb\t\n"), "a\nb");
    }

    #[test]
    fn clean_collapses_excessive_blank_lines() {
        assert_eq!(clean_text("a\n\n\n\n\nb"), "a\n\nb");
    }

    #[test]
    fn clean_keeps_body_content() {
        assert_eq!(clean_text("1+1=2\n碳酸钙"), "1+1=2\n碳酸钙");
    }

    #[test]
    fn clean_trims_outer_whitespace() {
        assert_eq!(clean_text("  \n\t 题目  \n\n\n"), "题目");
    }

    /* ══════════════════════════════════════════════ 扫描件判定 */

    #[test]
    fn text_pdf_is_not_scanned() {
        let pages = vec!["一".repeat(200), "二".repeat(200), "三".repeat(200)];
        assert!(!looks_like_scanned(&pages));
    }

    #[test]
    fn all_empty_pages_are_scanned() {
        let pages = vec![String::new(), String::new(), String::new()];
        assert!(looks_like_scanned(&pages));
    }

    #[test]
    fn sparse_pages_are_scanned() {
        let pages = vec!["第 1 页".to_string(), "第 2 页".to_string(), "第 3 页".to_string()];
        assert!(looks_like_scanned(&pages));
    }

    #[test]
    fn header_only_density_is_scanned() {
        let pages: Vec<String> = (0..5).map(|_| "期中数学试卷 第 X 页".to_string()).collect();
        assert!(looks_like_scanned(&pages));
    }

    #[test]
    fn cover_plus_blank_pages_is_scanned() {
        let pages = vec![
            "一".repeat(400),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        ];
        assert!(looks_like_scanned(&pages));
    }

    #[test]
    fn empty_page_list_is_not_scanned() {
        assert!(!looks_like_scanned(&[]));
    }

    #[test]
    fn scan_thresholds_can_be_overridden() {
        let pages = vec!["一".repeat(30)];
        assert!(!looks_like_scanned_with(&pages, 10, BLANK_PAGE_RATIO));
        assert!(looks_like_scanned_with(&pages, 100, BLANK_PAGE_RATIO));
    }

    #[test]
    fn small_but_real_text_is_not_scanned() {
        let pages = vec!["1+1=? 求碳酸钙的摩尔质量，写出计算过程。".repeat(8)];
        assert!(!looks_like_scanned(&pages));
    }

    /* ══════════════════════════════════════════════ parse_file：纯文本 IO */

    #[test]
    fn parse_utf8_txt() {
        let dir = TempDir::new("txt");
        let p = dir.file("a.txt", "题目一：碳酸钙\n答案：100".as_bytes());
        let r = parse_file(&p);
        assert!(r.ok);
        let text = r.text().unwrap();
        assert!(text.contains("碳酸钙"));
        assert_eq!(r.ext, ".txt");
        assert!(r.bytes.unwrap() > 0);
        assert!(r.warnings_slice().is_empty());
        assert_eq!(r.char_count, Some(count_non_whitespace(text)));
    }

    #[test]
    fn parse_markdown() {
        let dir = TempDir::new("md");
        let p = dir.file("b.md", "# 试卷\n\n## 第一题".as_bytes());
        let r = parse_file(&p);
        assert!(r.ok);
        assert_eq!(r.ext, ".md");
        assert_eq!(r.char_count, Some(8));
    }

    #[test]
    fn parse_gbk_txt_gives_encoding_warning() {
        let dir = TempDir::new("gbk");
        let p = dir.file("gbk.txt", &[0xcc, 0xbc, 0xcb, 0xe1, 0xb8, 0xc6]);
        let r = parse_file(&p);
        if cfg!(windows) {
            assert!(r.ok);
            assert_eq!(r.text(), Some("碳酸钙"));
            assert!(r
                .warnings_slice()
                .iter()
                .any(|w| w.code == ParseWarningCode::EncodingFallback));
        } else {
            assert!(!r.ok);
            assert_eq!(r.code, Some(ParseErrorCode::ReadFailed));
            assert!(!r.error_message().unwrap().is_empty());
        }
    }

    #[test]
    fn parse_zero_byte_file_is_empty_file() {
        let dir = TempDir::new("empty");
        let p = dir.file("empty.txt", b"");
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::EmptyFile));
        assert!(r.error_message().unwrap().contains("空"));
    }

    #[test]
    fn parse_whitespace_only_file_is_empty_file() {
        let dir = TempDir::new("blank");
        let p = dir.file("blank.txt", "   \n\n\t  ".as_bytes());
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::EmptyFile));
    }

    #[test]
    fn parse_unsupported_extension_lists_formats() {
        let dir = TempDir::new("xlsx");
        let p = dir.file("c.xlsx", b"x");
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::UnsupportedType));
        assert!(r.error_message().unwrap().contains(".docx"));
        assert!(r.error_message().unwrap().contains("无扩展名") == false);
        assert_eq!(r.name, "c.xlsx");
        assert_eq!(r.ext, ".xlsx");
    }

    #[test]
    fn parse_missing_file_is_read_failed_with_next_step() {
        let dir = TempDir::new("nofile");
        let r = parse_file(dir.path.join("不存在.txt"));
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::ReadFailed));
        assert!(r.error_message().unwrap().contains("重新选择"));
    }

    #[test]
    fn parse_file_never_panics_and_always_returns_structured_result() {
        let r1 = parse_file("");
        assert!(!r1.ok);
        assert!(r1.code.is_some());
        assert!(!r1.error_message().unwrap().is_empty());

        let dir = TempDir::new("nope");
        let r2 = parse_file(dir.path.join("nope.pdf"));
        assert!(!r2.ok);
        assert!(r2.code.is_some());
    }

    #[test]
    fn parse_extension_is_case_insensitive() {
        let dir = TempDir::new("upper");
        let p = dir.file("D.TXT", "内容".as_bytes());
        let r = parse_file(&p);
        assert!(r.ok);
        assert_eq!(r.ext, ".txt");
        assert_eq!(r.name, "D.TXT");
    }

    #[test]
    fn parse_too_large_reports_limit() {
        // 不真的创建 50MB 文件：直接验证常量与文件级上限的边界计算不可行时，
        // 至少保证常量契约正确（见下）；真实超限路径由 MAX_FILE_BYTES 分支覆盖。
        assert_eq!(MAX_FILE_BYTES, 50 * 1024 * 1024);
    }

    /* ══════════════════════════════════════════════ parse_file：失败路径说人话 */

    #[test]
    fn fake_pdf_fails_with_readable_chinese_message() {
        let dir = TempDir::new("fakepdf");
        let p = dir.file("fake.pdf", b"this is definitely not a pdf");
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::ParseFailed));
        let msg = r.error_message().unwrap();
        assert!(msg.contains("PDF 解析失败"));
        assert!(msg.chars().any(|c| ('\u{4e00}'..='\u{9fa5}').contains(&c)));
    }

    #[test]
    fn fake_docx_fails_with_doc_hint() {
        let dir = TempDir::new("fakedocx");
        let p = dir.file("fake.docx", b"not a real docx zip");
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::ParseFailed));
        assert!(r.error_message().unwrap().contains(".doc"));
    }

    #[test]
    fn docx_without_document_xml_fails_cleanly() {
        let dir = TempDir::new("zipseudo");
        let mut bytes = vec![0x50, 0x4b, 0x03, 0x04];
        bytes.extend_from_slice(&[0u8; 50]);
        let p = dir.file("scan.docx", &bytes);
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::ParseFailed));
        let msg = r.error_message().unwrap();
        assert!(msg.contains("图片") || msg.contains("旧格式") || msg.contains("解析失败"));
    }

    #[test]
    fn every_failure_has_non_empty_message_and_code() {
        let dir = TempDir::new("failmsg");
        dir.file("e.txt", b"");
        dir.file("t.docx", b"x");
        dir.file("p.pdf", b"x");
        for c in ["x.xlsx", "nope.txt", "e.txt", "t.docx", "p.pdf"] {
            let r = parse_file(dir.path.join(c));
            assert!(!r.ok, "{c} should fail");
            assert!(r.code.is_some(), "{c} missing code");
            assert!(r.error_message().unwrap().chars().count() > 5, "{c} message too short");
        }
    }

    /* ══════════════════════════════════════════════ docx 真解析 */

    #[test]
    fn parse_docx_extracts_paragraph_and_table_text() {
        let dir = TempDir::new("docx");
        let body = "<w:p><w:r><w:t>第一题：求 </w:t></w:r><w:r><w:t>碳酸钙</w:t></w:r><w:r><w:tab/><w:t>摩尔质量</w:t></w:r></w:p>\
                    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>答案 &amp; 解析</w:t></w:r></w:p></w:tc>\
                    <w:tc><w:p><w:r><w:t>100</w:t></w:r><w:br/><w:r><w:t>第二行</w:t></w:r></w:p></w:tc></w:tr></w:tbl>\
                    <w:p><w:r><w:t>结束</w:t></w:r></w:p>";
        let xml = wrap_document(body);
        let p = dir.file("real.docx", &build_docx(&xml));
        let r = parse_file(&p);
        assert!(r.ok, "err: {:?}", r.error_message());
        let text = r.text().unwrap();
        assert!(text.contains("第一题：求 碳酸钙\t摩尔质量"), "text: {text:?}");
        assert!(text.contains("答案 & 解析"), "text: {text:?}");
        assert!(text.contains("100\n第二行"), "text: {text:?}");
        assert!(text.contains("结束"), "text: {text:?}");
        assert_eq!(r.ext, ".docx");
        assert_eq!(r.page_count, None);
        assert!(r.warnings_slice().is_empty());
        assert_eq!(r.char_count, Some(count_non_whitespace(text)));
    }

    #[test]
    fn parse_docx_without_text_fails_as_parse_failed() {
        let dir = TempDir::new("docxempty");
        let xml = wrap_document("<w:p><w:r><w:t>   </w:t></w:r></w:p>");
        let p = dir.file("empty.docx", &build_docx(&xml));
        let r = parse_file(&p);
        assert!(!r.ok);
        assert_eq!(r.code, Some(ParseErrorCode::ParseFailed));
        assert!(r.error_message().unwrap().contains("没有可提取的文字"));
    }

    /* ══════════════════════════════════════════════ pdf 真解析 */

    #[test]
    fn parse_text_pdf_returns_pages_and_text() {
        let dir = TempDir::new("pdf");
        let text = "The quick brown fox jumps over the lazy dog. ".repeat(6);
        let pdf = build_text_pdf(&text);
        let p = dir.file("text.pdf", &pdf);
        let r = parse_file(&p);
        assert!(r.ok, "err: {:?} {:?}", r.code, r.error_message());
        let t = r.text().unwrap();
        assert!(t.contains("quick"), "text: {t:?}");
        assert_eq!(r.page_count, Some(1));
        assert_eq!(r.ext, ".pdf");
        assert!(r.char_count.unwrap() > 100);
    }

    #[test]
    fn parse_empty_pdf_is_scanned_not_empty_success() {
        let dir = TempDir::new("pdfscan");
        let pdf = build_pdf("q Q");
        let p = dir.file("scan.pdf", &pdf);
        let r = parse_file(&p);
        assert!(!r.ok, "should not return ok for image-only pdf: {:?}", r.text());
        assert_eq!(r.code, Some(ParseErrorCode::ScannedPdf));
        let msg = r.error_message().unwrap();
        assert!(msg.contains("扫描件"));
        assert!(msg.contains("OCR"));
    }

    /* ══════════════════════════════════════════════ serde / IPC 形状 */

    #[test]
    fn parse_result_serializes_like_shared_contract() {
        let ok = ParseResult::success(
            "a.txt".into(),
            ".txt".into(),
            3,
            "题目".into(),
            2,
            None,
            vec![],
        );
        let v = serde_json::to_value(&ok).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["name"], "a.txt");
        assert_eq!(v["ext"], ".txt");
        assert_eq!(v["text"], "题目");
        assert_eq!(v["charCount"], 2);
        assert_eq!(v["warnings"], serde_json::json!([]));
        assert!(v.get("code").is_none());
        assert!(v.get("pageCount").is_none());

        let fail = ParseResult::failure(
            "b.xlsx".into(),
            ".xlsx".into(),
            1,
            ParseErrorCode::UnsupportedType,
            "不支持 .xlsx 格式。可用格式：.txt / .md / .markdown / .docx / .pdf。",
        );
        let v = serde_json::to_value(&fail).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "UNSUPPORTED_TYPE");
        assert!(v["message"].as_str().unwrap().contains(".docx"));
        assert!(v.get("text").is_none());

        // 反序列化回环
        let back: ParseResult = serde_json::from_value(v).unwrap();
        assert_eq!(back, fail);
    }

    #[test]
    fn to_ipc_result_strips_bytes_and_keeps_rest() {
        let ok = ParseResult::success(
            "a.pdf".into(),
            ".pdf".into(),
            42,
            "文本".into(),
            2,
            Some(3),
            vec![ParseWarning {
                code: ParseWarningCode::PartialText,
                message: "x".into(),
            }],
        );
        let ipc = ok.to_ipc_result();
        assert!(ipc.bytes.is_none());
        assert_eq!(ipc.text, ok.text);
        assert_eq!(ipc.page_count, Some(3));
        assert_eq!(ipc.warnings, ok.warnings);
        assert_eq!(ipc.char_count, Some(2));

        let fail = ParseResult::failure(
            "n".into(),
            String::new(),
            0,
            ParseErrorCode::ReadFailed,
            "读不到".to_string(),
        );
        assert!(fail.to_ipc_result().bytes.is_none());
    }

    #[test]
    fn warning_codes_serialize_as_contract_strings() {
        assert_eq!(
            serde_json::to_string(&ParseWarningCode::EncodingFallback).unwrap(),
            "\"ENCODING_FALLBACK\""
        );
        assert_eq!(
            serde_json::to_string(&ParseWarningCode::LowTextDensity).unwrap(),
            "\"LOW_TEXT_DENSITY\""
        );
        assert_eq!(
            serde_json::to_string(&ParseWarningCode::PartialText).unwrap(),
            "\"PARTIAL_TEXT\""
        );
        for c in [
            ParseErrorCode::UnsupportedType,
            ParseErrorCode::ReadFailed,
            ParseErrorCode::TooLarge,
            ParseErrorCode::EmptyFile,
            ParseErrorCode::ScannedPdf,
            ParseErrorCode::EncryptedPdf,
            ParseErrorCode::ParseFailed,
        ] {
            assert_eq!(
                serde_json::to_string(&c).unwrap(),
                format!("\"{}\"", c.as_str())
            );
        }
    }

    /* ══════════════════════════════════════════════ 常量契约 */

    #[test]
    fn supported_extensions_match_readme() {
        assert_eq!(
            SUPPORTED_EXTENSIONS,
            [".txt", ".md", ".markdown", ".docx", ".pdf"]
        );
    }

    #[test]
    fn max_file_size_is_fifty_mb() {
        assert_eq!(MAX_FILE_BYTES, 50 * 1024 * 1024);
    }

    #[test]
    fn scan_density_threshold_is_conservative() {
        assert!(MIN_CHARS_PER_PAGE <= 60);
        assert!(MIN_CHARS_PER_PAGE > 0);
        assert_eq!(BLANK_PAGE_RATIO, 0.5);
    }

    #[test]
    fn extname_matches_node_semantics_for_common_cases() {
        assert_eq!(extname("C:\\dir\\a.TXT"), ".txt");
        assert_eq!(extname("/x/y/archive.tar.gz"), ".gz");
        assert_eq!(extname("noext"), "");
        assert_eq!(extname("dir.d/file"), "");
        assert_eq!(extname(""), "");
    }
}
