//! 隐私保险箱 / 导出脱敏（移植自旧 Electron 版 `src/main/io/privacy-vault.ts`，Q7）。
//!
//! 让审计/对账记录可以外发而不带学生身份。先破一个误解：**直接对考号算 SHA256 不是脱敏**
//! （考号空间仅百万级，导出文件可被彩虹表反查）。因此：
//! - 跨题关联键用 `HMAC(本机密钥, examId|考号)`，无密钥无法枚举，离开本机不可反推；
//! - 转写文本里的姓名/考号在写入/导出前擦除（学生常在卷面空白处自曝）；
//! - 导出 JSONL 再扫一遍，出现疑似裸考号 / PII 字段 / 密钥就**硬阻断**（不警告后继续）。
//!
//! 移植范围与未验证边界（诚实标注）：
//! - 本模块只吃内存中的密钥字节 `&[u8]` 与纯文本，不碰文件系统 / 网络 / 系统钥匙串，可完整单测。
//! - 旧版密钥托管走 Electron safeStorage(DPAPI)，是薄绑定；Rust + 外部 Chrome/CDP 架构下
//!   本机密钥从何而来、如何持久化由 services/本机密钥管理负责，**⚠ 未在真机/DPAPI 验证、未接线**。
//! - 旧版 `redactAuditRecord`（paperKey 盲化、transcripts/comment 擦除、不改入参）操作的审计
//!   记录 / transcripts 导出域对应尚未移植的 `grading-audit`；Rust 侧暂无该记录类型与调用方，
//!   故本切片不凭空造 AuditRecord 结构。其所需原语（[`make_student_blind_id`]、
//!   [`scrub_transcript_pii`]）已就绪，待审计导出域移植时接入；旧测试中审计 2 例随该域补。

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HIDDEN: &str = "[已隐藏]";

/* --------------------------------------------------------------- HMAC 盲索引 */

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// 标准 HMAC-SHA256，返回 64 字符 hex。不引 hmac/hex 依赖（sha2 已有，HMAC 仅两次 digest）。
fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut k: Vec<u8> = if key.len() > BLOCK {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(BLOCK, 0u8);

    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_d = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_d.as_slice());
    let out = outer.finalize();

    hex_encode(out.as_slice())
}

/// 学生跨题关联盲键：同人同考试稳定，离开本机无密钥不可反推。空考号给 `anon`（不拿空串算哈希）。
pub fn make_student_blind_id(secret: &[u8], exam_id: &str, exam_no: &str) -> String {
    let trimmed = exam_no.trim();
    if trimmed.is_empty() {
        return "anon".to_string();
    }
    let msg = format!("{}|{}", exam_id, trimmed);
    let hex = hmac_sha256_hex(secret, msg.as_bytes());
    hex.chars().take(20).collect() // 旧版 digest('hex').slice(0,20)
}

/* --------------------------------------------------------------- 转写脱敏 */

fn prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?:姓名|考生|我是|班级|考号|学号|准考证号)\s*[:：是为]?\s*[\u{4e00}-\u{9fa5}A-Za-z0-9]{2,18}",
        )
        .unwrap()
    })
}

fn id_card_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // 15 位数字，或 15 + (2 数字 + 末位数字/X) = 18 位身份证。
    RE.get_or_init(|| Regex::new(r"\b[0-9]{15}(?:[0-9]{2}[0-9Xx])?\b").unwrap())
}

/// 擦除转写文本中的个人信息，保留学科作答正文。
///
/// 已知真名/考号走精确替换（手写姓名常无前缀）；再用前缀自曝正则与身份证正则兜底。
/// 替换占位 `[已隐藏]` 刻意不含“姓名/考号”等触发词，避免被后续正则二次匹配成套娃。
pub fn scrub_transcript_pii(
    text: &str,
    known_name: Option<&str>,
    known_exam_no: Option<&str>,
) -> String {
    let mut out = text.to_string();

    if let Some(n) = known_name {
        if n.chars().count() >= 2 {
            out = out.replace(n, HIDDEN);
        }
    }
    if let Some(e) = known_exam_no {
        if e.chars().count() >= 5 {
            out = out.replace(e, HIDDEN);
        }
    }

    out = prefix_re().replace_all(&out, HIDDEN).into_owned();
    out = id_card_re().replace_all(&out, HIDDEN).into_owned();
    out
}

/* --------------------------------------------------------------- 导出扫描 */

const PII_KEYS: &[&str] = &[
    "name",
    "studentName",
    "examNo",
    "studentNo",
    "idCard",
    "phone",
    "mobile",
    "class",
    "姓名",
    "考号",
    "学号",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PiiFinding {
    /// `pii-key` | `raw-id` | `secret`
    pub kind: String,
    pub sample: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PiiScanResult {
    pub clean: bool,
    pub findings: Vec<PiiFinding>,
}

fn pii_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let keys = PII_KEYS.join("|");
        // "(key)"\s*:\s*" 后接 1~40 个非引号非空白值 "；(?i) 对齐旧 new RegExp(..., 'i')。
        let pat = format!(r#"(?i)"({})"\s*:\s*"[^"\s]{{1,40}}""#, keys);
        Regex::new(&pat).unwrap()
    })
}

fn raw_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b[0-9]{8,18}\b").unwrap())
}

fn hex16_quoted_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)"[0-9a-f]{16,}""#).unwrap())
}

fn secret_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"sk-[A-Za-z0-9]{10,}").unwrap())
}

/// 扫描待导出 JSONL 文本。刻意“宁多拦”：一行可同时报 pii-key / raw-id / secret。
pub fn scan_export_pii(jsonl: &str) -> PiiScanResult {
    let mut findings: Vec<PiiFinding> = Vec::new();

    for line in jsonl.split('\n') {
        if line.trim().is_empty() {
            continue;
        }

        // PII 字段键：一行命中一个即跳出键循环（与旧版 break 一致），再继续 raw-id/secret。
        if let Some(m) = pii_key_re().find(line) {
            let s = m.as_str();
            let sample: String = s.chars().take(60).collect();
            findings.push(PiiFinding { kind: "pii-key".to_string(), sample });
        }

        // 裸数字（考号/身份证等 8~18 位）；整行含 16+ 位引号十六进制（哈希/时间戳）时排除。
        if let Some(d) = raw_id_re().find(line) {
            if !hex16_quoted_re().is_match(line) {
                findings.push(PiiFinding {
                    kind: "raw-id".to_string(),
                    sample: d.as_str().to_string(),
                });
            }
        }

        if secret_re().is_match(line) {
            findings.push(PiiFinding { kind: "secret".to_string(), sample: "sk-***".to_string() });
        }
    }

    PiiScanResult { clean: findings.is_empty(), findings }
}

/// 导出前硬阻断：不干净返回 Err（绝不“警告后继续”），调用方/? 或 UI 显示阻断原因。
pub fn assert_export_pii_clean(jsonl: &str) -> Result<(), String> {
    let scan = scan_export_pii(jsonl);
    if scan.clean {
        return Ok(());
    }
    let detail = scan
        .findings
        .iter()
        .take(5)
        .map(|f| format!("{}:{}", f.kind, f.sample))
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!("导出被阻断：检测到疑似个人信息（{}）。请先脱敏或改用盲索引后重试。", detail))
}

/* =================================================================== */
#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"unit-test-secret";

    #[test]
    fn blind_id_stable_distinct_anon_and_hex() {
        let a = make_student_blind_id(SECRET, "exam-1", "001");
        let a_trim = make_student_blind_id(SECRET, "exam-1", "  001 ");
        assert_eq!(a, a_trim, "考号 trim 后同人稳定");
        assert_eq!(a.len(), 20);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, "001");

        let b_no = make_student_blind_id(SECRET, "exam-1", "002");
        let b_exam = make_student_blind_id(SECRET, "exam-2", "001");
        let b_key = make_student_blind_id(b"other-secret", "exam-1", "001");
        assert_ne!(a, b_no);
        assert_ne!(a, b_exam);
        assert_ne!(a, b_key);

        assert_eq!(make_student_blind_id(SECRET, "e", ""), "anon");
        assert_eq!(make_student_blind_id(SECRET, "e", "   "), "anon");
    }

    #[test]
    fn scrub_known_name_examno_and_self_report() {
        let out = scrub_transcript_pii("学生张三，考号 00123 作答", Some("张三"), Some("00123"));
        assert!(!out.contains("张三"));
        assert!(!out.contains("00123"));
        assert!(out.contains(HIDDEN));

        // 带前缀的自曝（姓名/我是/考号）
        for txt in ["姓名：李四", "我是王五", "考号 12345678901"] {
            let r = scrub_transcript_pii(txt, None, None);
            assert!(r.contains(HIDDEN), "应脱敏: {} -> {}", txt, r);
            assert!(!r.contains("李四") && !r.contains("王五") && !r.contains("12345678901"));
        }
    }

    #[test]
    fn scrub_id_card_18_and_keeps_normal_answer() {
        let id18 = "身份证 110101199001011234 结束";
        let r = scrub_transcript_pii(id18, None, None);
        assert!(r.contains(HIDDEN) && !r.contains("110101199001011234"));

        // 正常作答：短数字、无 PII 前缀/长数字，不被过度替换。
        let normal = "本题选 A，计算得 42 分。";
        let r2 = scrub_transcript_pii(normal, None, None);
        assert_eq!(r2, normal);
        assert!(!r2.contains(HIDDEN));

        // 短于门槛的已知姓名/考号不做字面替换（避免单字/短号误伤）。
        let r3 = scrub_transcript_pii("张三", Some("张"), Some("12"));
        assert!(!r3.contains(HIDDEN));
        assert!(r3.contains("张三"));
    }

    #[test]
    fn scan_dirty_pii_key_raw_id_secret() {
        let j_name = r#"{"paperKey":"x","name":"张三","score":90}"#;
        let s1 = scan_export_pii(j_name);
        assert!(!s1.clean);
        assert!(s1.findings.iter().any(|f| f.kind == "pii-key"));

        let j_id = r#"{"paperKey":"12345678901","score":88}"#;
        let s2 = scan_export_pii(j_id);
        assert!(!s2.clean);
        assert!(s2.findings.iter().any(|f| f.kind == "raw-id"));

        let j_sec = r#"{"note":"key sk-ABCDEFGHIJKLMNOP1234"}"#;
        let s3 = scan_export_pii(j_sec);
        assert!(!s3.clean);
        let sec = s3.findings.iter().find(|f| f.kind == "secret").unwrap();
        assert_eq!(sec.sample, "sk-***");
    }

    #[test]
    fn scan_clean_blind_index_and_hex_hash_passes() {
        // 盲索引（20 hex）+ 长十六进制哈希引号串：无 PII 键、无 8-18 位纯数字、无 sk-。
        let line = r#"{"paperKey":"a1b2c3d4e5f60718a1b2","hash":"0123456789abcdef0123456789abcdef","score":90}"#;
        let s = scan_export_pii(line);
        assert!(s.clean, "findings={:?}", s.findings);
        assert!(assert_export_pii_clean(line).is_ok());
    }

    #[test]
    fn assert_blocks_dirty_and_allows_clean() {
        let dirty = r#"{"examNo":"20240001","name":"李四"}"#;
        let err = assert_export_pii_clean(dirty).unwrap_err();
        assert!(err.contains("导出被阻断"));
        assert!(assert_export_pii_clean(r#"{"paperKey":"abcdef0123456789abcd","score":1}"#).is_ok());
    }
}
