/**
 * 最小 PNG 编码器（8-bit 灰度，无滤波）。
 *
 * ── 为什么自己写 ────────────────────────────────────────────────
 * 仿真需要产出**真的 PNG 文件**：一是让人能肉眼看扫描件长什么样
 * （否则"仿真"只是我口头声称的），二是 `page/quality.ts` 的
 * `parsePngSize` 直接读 IHDR，用它校验"我们生成的图能被质量闸门正确读尺寸"。
 *
 * 引第三方图像库（sharp/canvas）会给一个**本可以零依赖**的仿真测试
 * 塞进原生编译产物，代价远大于这 60 行。
 */
import { deflateSync } from 'node:zlib';

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) c = CRC_TABLE[(c ^ bytes[i]!) & 0xff]! ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type: string, data: Uint8Array): Buffer {
  const typeBytes = Buffer.from(type, 'ascii');
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBytes, Buffer.from(data)])), 0);
  return Buffer.concat([len, typeBytes, Buffer.from(data), crcBuf]);
}

/**
 * 把灰度矩阵（0=黑，255=白）编码成 PNG。
 * 每行前置一个 filter 字节 0（None）—— 对合成图来说压缩率足够了。
 */
export function encodeGrayPng(matrix: readonly (readonly number[])[]): Buffer {
  const height = matrix.length;
  const width = matrix[0]?.length ?? 0;
  if (height === 0 || width === 0) throw new Error('encodeGrayPng: 空的灰度矩阵');

  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 0; // color type: grayscale
  ihdr[10] = 0; // compression
  ihdr[11] = 0; // filter
  ihdr[12] = 0; // interlace

  const raw = Buffer.alloc((width + 1) * height);
  for (let y = 0; y < height; y++) {
    const row = matrix[y]!;
    if (row.length !== width) throw new Error(`encodeGrayPng: 第 ${y} 行宽度不一致`);
    raw[y * (width + 1)] = 0;
    for (let x = 0; x < width; x++) {
      const v = row[x] ?? 255;
      raw[y * (width + 1) + 1 + x] = Math.max(0, Math.min(255, Math.round(v)));
    }
  }

  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  return Buffer.concat([
    signature,
    chunk('IHDR', ihdr),
    chunk('IDAT', deflateSync(raw, { level: 9 })),
    chunk('IEND', new Uint8Array(0)),
  ]);
}
