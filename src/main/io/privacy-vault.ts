/**
 * 隐私保险箱（Q7）—— 让审计记录可以外发对账，而不带学生身份。
 *
 * 先破一个常见误解：**直接对考号算 SHA256 不是脱敏**。
 * 考号空间只有百万级，外部拿到导出文件写十行脚本就能跑出彩虹表反查"谁考了几分"。
 * 所以：
 *   · 关联键用 HMAC(本机密钥, examId|考号)，没有密钥无法枚举
 *   · 明文映射单独加密存本机（PII 保险箱），**永不进导出通道**
 *   · 转写文本里的姓名/考号在写入前就擦掉（学生常在卷面空白处自曝）
 *   · 导出前再扫一遍，出现疑似裸考号/姓名键就直接抛错阻断
 *
 * 边界：密钥托管走 Electron safeStorage（DPAPI），是薄绑定、本机 Electron 起不来
 * 无法验证；本模块只吃内存里的密钥 Buffer，可被 vitest 完整覆盖。
 */

import { createHmac } from 'node:crypto';

/** 学生跨题关联键：同一个人在同一场考试里稳定，但离开本机不可反推 */
export function makeStudentBlindId(secret: Buffer, examId: string, examNo: string): string {
  const trimmed = String(examNo ?? '').trim();
  if (!trimmed) return 'anon';
  return createHmac('sha256', secret).update(`${examId}|${trimmed}`).digest('hex').slice(0, 20);
}

/**
 * 擦除转写文本里的个人信息，保留学科作答正文。
 *
 * 为什么按"已知值 + 正则"两条路一起走：学生手写的姓名往往没有前缀，
 * 只有拿到名单里的真名才能精确替换；没有名单时退化为正则（会漏，但不误伤）。
 */
export function scrubTranscriptPii(text: string, knownName?: string, knownExamNo?: string): string {
  let out = String(text ?? '');
  // 占位符刻意不含「姓名/考号」等触发词：否则替换结果会被下面的正则二次匹配，
  // 变成 [[个人信息已脱敏]] 这种套娃（实测踩过）。
  if (knownName && knownName.length >= 2) out = out.split(knownName).join('[已隐藏]');
  if (knownExamNo && knownExamNo.length >= 5) out = out.split(knownExamNo).join('[已隐藏]');

  out = out.replace(
    /(?:姓名|考生|我是|班级|考号|学号|准考证号)\s*[:：是为]?\s*[\u4e00-\u9fa5A-Za-z0-9]{2,18}/g,
    '[已隐藏]',
  );
  out = out.replace(/\b\d{15}(\d{2}[\dXx])?\b/g, '[已隐藏]');
  return out;
}

/** 疑似姓名的键名（导出 JSON 里出现这些键就说明脱敏漏了） */
const PII_KEYS = ['name', 'studentName', 'examNo', 'studentNo', 'idCard', 'phone', 'mobile', 'class', '姓名', '考号', '学号'];

/** 裸考号/身份证模式：连续 8~18 位数字（含纯数字串） */
const RAW_ID_LIKE = /\b\d{8,18}\b/;

export interface PiiScanResult {
  clean: boolean;
  findings: Array<{ kind: 'pii-key' | 'raw-id' | 'secret'; sample: string }>;
}

/**
 * 扫描一段待导出的 JSONL 文本。
 *
 * 刻意**不做"看起来像就行"的模糊判断**：宁可多拦（人工确认后放行），
 * 也不让一条含裸考号的记录流出去。
 */
export function scanExportPii(jsonl: string): PiiScanResult {
  const findings: PiiScanResult['findings'] = [];
  const lines = String(jsonl ?? '').split('\n');

  for (const line of lines) {
    if (!line.trim()) continue;
    for (const key of PII_KEYS) {
      // 匹配 "name":"张三" / "姓名":"张三"（允许前后空白与转义）
      const re = new RegExp(`"${key}"\\s*:\\s*"[^"\\s]{1,40}"`, 'i');
      const m = re.exec(line);
      if (m) {
        findings.push({ kind: 'pii-key', sample: m[0].slice(0, 60) });
        break;
      }
    }
    // 排除时间戳/哈希等长十六进制：只看纯数字串
    const digits = line.match(RAW_ID_LIKE);
    if (digits && !/"[0-9a-f]{16,}"/i.test(line)) {
      findings.push({ kind: 'raw-id', sample: digits[0] });
    }
    if (/sk-[A-Za-z0-9]{10,}/.test(line)) {
      findings.push({ kind: 'secret', sample: 'sk-***' });
    }
  }

  return { clean: findings.length === 0, findings };
}

/** 导出前硬断言：不干净就抛错，绝不"警告后继续" */
export function assertExportPiiClean(jsonl: string): void {
  const scan = scanExportPii(jsonl);
  if (!scan.clean) {
    const detail = scan.findings
      .slice(0, 5)
      .map((f) => `${f.kind}:${f.sample}`)
      .join('; ');
    throw new Error(`导出被阻断：检测到疑似个人信息（${detail}）。请先脱敏或改用盲索引后重试。`);
  }
}

/* ------------------------------------------------------------ 审计记录脱敏 */

export interface AuditRecordLike {
  [key: string]: unknown;
}

/**
 * 给一条审计记录做导出脱敏：转写擦 PII，paperKey 若是明文考号则替换成盲索引。
 * 返回新对象，不改入参（审计记录本身要保留原样在本机）。
 */
export function redactAuditRecord(
  record: AuditRecordLike,
  options: { secret: Buffer; examId: string; knownName?: string; knownExamNo?: string },
): AuditRecordLike {
  const copy: AuditRecordLike = { ...record };

  if (typeof copy.paperKey === 'string' && /^\d{6,}$/.test(copy.paperKey)) {
    copy.paperKey = makeStudentBlindId(options.secret, options.examId, copy.paperKey);
  }

  const transcripts = copy.transcripts;
  if (transcripts && typeof transcripts === 'object') {
    const scrubbed: Record<string, string> = {};
    for (const [k, v] of Object.entries(transcripts as Record<string, unknown>)) {
      scrubbed[k] = scrubTranscriptPii(String(v ?? ''), options.knownName, options.knownExamNo);
    }
    copy.transcripts = scrubbed;
  }

  if (typeof copy.comment === 'string') {
    copy.comment = scrubTranscriptPii(copy.comment, options.knownName, options.knownExamNo);
  }

  return copy;
}
