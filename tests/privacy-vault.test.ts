/**
 * 隐私保险箱单测。
 *
 * 每条都对着一次真实的"以为脱敏了其实没有"：
 *   · SHA256(考号) 可被彩虹表反查
 *   · 学生姓名出现在转写文本里（没有前缀，正则抓不到）
 *   · 导出前没人扫，含裸考号的记录直接发出去
 */
import { describe, it, expect } from 'vitest';
import {
  assertExportPiiClean,
  makeStudentBlindId,
  redactAuditRecord,
  scanExportPii,
  scrubTranscriptPii,
} from '@main/io/privacy-vault';

const SECRET = Buffer.from('a'.repeat(32));

describe('盲索引', () => {
  it('同一个人在同一场考试里稳定', () => {
    const a = makeStudentBlindId(SECRET, 'exam-1', '2024001');
    const b = makeStudentBlindId(SECRET, 'exam-1', '2024001');
    expect(a).toBe(b);
    expect(a).toHaveLength(20);
  });

  it('不同考试 / 不同密钥 / 不同考号 都不同', () => {
    const base = makeStudentBlindId(SECRET, 'exam-1', '2024001');
    expect(makeStudentBlindId(SECRET, 'exam-2', '2024001')).not.toBe(base);
    expect(makeStudentBlindId(Buffer.from('b'.repeat(32)), 'exam-1', '2024001')).not.toBe(base);
    expect(makeStudentBlindId(SECRET, 'exam-1', '2024002')).not.toBe(base);
  });

  it('空考号给 anon（不拿空串算哈希）', () => {
    expect(makeStudentBlindId(SECRET, 'exam-1', '  ')).toBe('anon');
  });

  it('★ 不是明文可逆：不含原始考号', () => {
    const id = makeStudentBlindId(SECRET, 'exam-1', '2024001');
    expect(id).not.toContain('2024001');
    expect(/^[0-9a-f]{20}$/.test(id)).toBe(true);
  });
});

describe('转写脱敏', () => {
  it('已知姓名与考号被替换', () => {
    const out = scrubTranscriptPii('张三的答案为免疫防御，考号 2024001', '张三', '2024001');
    expect(out).toContain('[已隐藏]');
    expect(out).toContain('免疫防御'); // 学科正文必须保留
  });

  it('带前缀的自曝被替换', () => {
    const out = scrubTranscriptPii('姓名：李四 班级：2304');
    expect(out).toContain('[已隐藏]');
    expect(out).not.toContain('李四');
  });

  it('18 位身份证被替换', () => {
    expect(scrubTranscriptPii('身份证 110101199001011234')).toContain('[已隐藏]');
  });

  it('没有个人信息的正常作答不被误伤', () => {
    const text = '②组肠道隐窝深度比①组低，③组比②组高';
    expect(scrubTranscriptPii(text)).toBe(text);
  });
});

describe('导出扫描', () => {
  it('含姓名字段 → 不干净', () => {
    const r = scanExportPii('{"paperKey":"p1","name":"张三"}');
    expect(r.clean).toBe(false);
    expect(r.findings[0]!.kind).toBe('pii-key');
  });

  it('含裸考号 → 不干净', () => {
    const r = scanExportPii('{"paperKey":"2024001234"}');
    expect(r.clean).toBe(false);
    expect(r.findings.some((f) => f.kind === 'raw-id')).toBe(true);
  });

  it('含密钥 → 不干净', () => {
    expect(scanExportPii('{"apiKey":"sk-abcdefghijklmn"}').clean).toBe(false);
  });

  it('盲索引 + 哈希的干净记录通过', () => {
    const line = JSON.stringify({
      paperKey: 'a1b2c3d4e5f60718293a',
      rubricHash: '0f1e2d3c4b5a69788796',
      transcripts: { '1': '免疫防御' },
      score: 8,
    });
    expect(scanExportPii(line).clean).toBe(true);
    expect(() => assertExportPiiClean(line)).not.toThrow();
  });

  it('★ 不干净时 assert 必须抛错（不是警告后继续）', () => {
    expect(() => assertExportPiiClean('{"name":"张三"}')).toThrow(/导出被阻断/);
  });
});

describe('审计记录脱敏', () => {
  it('明文考号 paperKey 被替换成盲索引', () => {
    const out = redactAuditRecord(
      { paperKey: '2024001', transcripts: { '1': '张三写的免疫防御' }, comment: '张三作答' },
      { secret: SECRET, examId: 'exam-1', knownName: '张三' },
    );
    expect(out.paperKey).not.toBe('2024001');
    expect(String(out.paperKey)).toHaveLength(20);
    expect(JSON.stringify(out)).not.toContain('张三');
  });

  it('不改入参（本机审计记录保持原样）', () => {
    const rec = { paperKey: '2024001', transcripts: { '1': '张三' } };
    redactAuditRecord(rec, { secret: SECRET, examId: 'e', knownName: '张三' });
    expect(rec.paperKey).toBe('2024001');
    expect(rec.transcripts['1']).toBe('张三');
  });
});
