/**
 * 平台适配包契约 —— 真实网页适配的唯一扩展点。
 *
 * 为什么要有这一层（而不是继续往 `platform-presets.ts` 里堆选择器）：
 * 真实平台的差异不是"选择器不同"而是"形态不同"——好分数用 SVG `<image>`、
 * 光大用 Canvas、智学网跨 iframe、AMEQP 靠 hidden 字段同步状态。
 * 一组通用候选链命中不了任何一种（实测：本项目预设与七天/智学/好分数的
 * 真实选择器零重叠）。所以每个平台一个包，核心只依赖本契约。
 *
 * 设计约束（与仓库既有纪律一致）：
 *  1. **只读**。这里只声明"怎么读页面"，不声明"怎么填分/提交"。
 *     写操作留在薄绑定里（`page/auto-runner.ts`），因为受控组件必须走
 *     `Input.insertText`，纯 DOM 赋值对 React/Vue 无效，且无法用 vitest 验证。
 *  2. **纯函数**。所有方法只吃 `Document` / `URL`，便于 jsdom 直接测。
 *  3. **失败要具体**。`checkSubmit` 返回原因列表，而不是一个 false——
 *     "提交被拒"和"没检查"在日志里必须长得不一样（AGENTS §6.1）。
 */

/** 一个可写入的评分单元（输入框、给分按钮、contenteditable 都归一成这个） */
export interface ScoreUnit {
  /** 稳定标识：DOM id 优先；没有 id 时用生成的位置键（如 `tbs:2`） */
  id: string;
  /** 人读标签，如「第 20 题」「(1)」；取不到时给空串 */
  label: string;
  /** 平台标称满分；读不到给 null（**不要猜**，猜错会让超分校验失效） */
  maxScore: number | null;
}

/** 当前页面上的一份答卷（图片集合 + 稳定身份） */
export interface PaperSnapshot {
  /** 去签名后的图片键，顺序保留 */
  imageKeys: string[];
  /** 对 imageKeys 排序去重后的 JSON，用于"同一份卷"比较 */
  identity: string;
}

/** 提交前的只读校验结果 */
export interface SubmitCheck {
  ok: boolean;
  /** 不通过的具体原因，逐条可读 */
  reasons: string[];
  /** 各评分单元的当前值；空串/非法值记为 null */
  values: (number | null)[];
}

export interface PlatformAdapter {
  /** 平台标识，与目录名一致 */
  readonly id: string;
  readonly name: string;
  /** 只有命中才算这个平台；近似域名必须为 false（防串台） */
  matches(url: URL): boolean;
  /** 批改页三特征（图 + 分数框 + 提交）齐备；单有提交按钮不算 */
  detect(doc: Document): boolean;
  /** 题目级唯一键（同一题换学生不变），取不到返回 null */
  readTaskKey(url: URL, doc: Document): string | null;
  /** 当前答卷快照；页面还没加载完返回 null */
  readPaper(doc: Document): PaperSnapshot | null;
  /** 当前可写入的评分单元 */
  readScoreUnits(doc: Document): ScoreUnit[];
  /** 提交前校验：图片没换、分数齐全合法、按钮可用 */
  checkSubmit(doc: Document, expected: PaperSnapshot): SubmitCheck;
}

/* ------------------------------------------------------------------ 工具 */

/**
 * 图片稳定键：去掉会抖动的签名/缓存参数，保留决定"这是哪张图"的裁切指令。
 *
 * 为什么不能直接用 `img.src`：
 *  - 好分数/七天的 OSS URL 每次都带新的 `Signature`/`Expires`，同一份卷两次读取
 *    也不相等 → 会把"没换卷"误判成"换卷"（进而重复批改）。
 *  - 但 `x-oss-process` 里的 `crop,x_y_w_h` 决定答题区域，**必须保留**；
 *    丢了它，同一张答题卡不同题区会被当成同一份。
 */
export function stableImageKey(raw: string): string | null {
  if (typeof raw !== 'string' || !raw.trim()) return null;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;

  const keep = new URLSearchParams();
  // x-oss-process 只保留非签名指令（签名不会出现在这里），其余参数一律丢弃
  const oss = url.searchParams.get('x-oss-process');
  if (oss) {
    const ops = oss
      .split('/')
      .map((x) => x.trim())
      .filter((x) => /^(image\/)?(auto-orient|crop|resize|rotate|quality|format)(,|$)/i.test(x));
    if (ops.length) keep.set('x-oss-process', ops.join('/'));
  }
  // 已知的签名/缓存参数直接丢掉（显式列白名单的反面：只保留上面一个）
  const q = keep.toString();
  return `${url.origin}${url.pathname}${q ? '?' + q : ''}`;
}

/** 从图片列表生成快照；一张都没有返回 null（"还没加载"必须与"加载出空"区分） */
export function snapshotOf(imageKeys: (string | null)[]): PaperSnapshot | null {
  const keys = imageKeys.filter((k): k is string => !!k);
  if (!keys.length) return null;
  return { imageKeys: keys, identity: JSON.stringify([...new Set(keys)].sort()) };
}

/** 解析 `inputByKey(event, i, n, max)` 里的满分；不执行页面代码，只读属性文本 */
export function maxScoreFromOnkeydown(handler: string | null): number | null {
  if (!handler) return null;
  const m = handler.match(/\binputByKey\s*\(\s*event\s*,\s*\d+\s*,\s*\d+\s*,\s*(\d+(?:\.\d+)?)\s*\)/);
  if (!m) return null;
  const n = Number(m[1]);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

/** 分数文本 → 数字；只接受纯数值（"8/10"、"6分"、空串一律 null，不猜） */
export function parseScore(raw: string): number | null {
  const s = String(raw ?? '').trim();
  if (!/^\d+(?:\.\d+)?$/.test(s)) return null;
  const n = Number(s);
  return Number.isFinite(n) ? n : null;
}

/** 可见性判定：rect 非零 + display/visibility；不看 opacity（0 透明但可点仍是坑） */
export function isVisible(el: Element | null): boolean {
  if (!el) return false;
  const rect = el.getBoundingClientRect();
  if (rect.width <= 0 || rect.height <= 0) return false;
  const view = el.ownerDocument?.defaultView;
  if (!view) return true;
  const st = view.getComputedStyle(el);
  return st.display !== 'none' && st.visibility !== 'hidden' && st.visibility !== 'collapse';
}
