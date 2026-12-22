//! 稳定选择器生成器 —— 从 Electron 版 `src/shared/selector.ts` 原样移植。
//!
//! 抽出来的理由（沿用 TS 的说明）：这段逻辑决定拾取能不能用，是整个 Phase 2
//! 最该被测的部分；留在 preload 里只能靠真实 Electron 跑。抽成纯模块后可单测，
//! 不依赖 GUI。
//!
//! 设计取舍：
//!  - 优先 id → 语义化属性 → 稳定 class → nth-of-type 路径
//!  - **排除哈希类名**（css-xxxx / sc-xxx / 含 6 位以上十六进制），
//!    因为这类类名是构建工具生成的，平台一次发版就全变，比不用还糟
//!  - 路径最长 6 层，避免生成又长又脆的选择器
//!
//! ## Rust 版怎么处理 `Document`
//!
//! TS 版直接吃 `Element` / `Document`。Rust 主进程没有 DOM，也不该为了跑选择器
//! 引入 jsdom 一类的几 MB 依赖去解析整页（见 `dom_probe.rs` 的说明），所以：
//!
//!  - 需要 DOM 的函数改吃 [`PageDom`] —— 一个**只读查询**抽象，每个方法对应一个
//!    DOM API。测试用迷你 DOM 实现它（`adapters::testdom`），真机由 CDP 层实现。
//!  - 或者根本不实现 `PageDom`：把本模块导出的页面脚本
//!    （[`BUILD_SELECTOR_SCRIPT`] / [`STRUCTURE_FINGERPRINT_SCRIPT`] /
//!    [`SELECTOR_STILL_VALID_SCRIPT`]）经 CDP 注入，让浏览器用**与 TS 逐字相同的 JS**
//!    算好，只把结果字符串传回来。这是运行时推荐的路径。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

/* --------------------------------------------------------- DOM 抽象 */

/// 元素句柄。含义由 [`PageDom`] 的实现解释（迷你 DOM 里是节点下标，CDP 实现里可以是
/// 页面侧保存的元素序号）。句柄只在产生它的那个 `PageDom` 上有意义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ElRef(pub usize);

/// 选择器语法非法。对应 TS 里 `querySelectorAll` 抛出的 `SyntaxError` 被 `catch` 的分支。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorError(pub String);

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for SelectorError {}

/// `el.getBoundingClientRect()` 里可见性判定要用的部分。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BoundingRect {
    pub width: f64,
    pub height: f64,
}

/// `getComputedStyle(el)` 里可见性判定要用的部分。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComputedStyle {
    /// `display`
    pub display: String,
    /// `visibility`
    pub visibility: String,
}

/// 代替 TS 里的 `Document`：**只读**查询，不点、不填、不改 DOM。
///
/// 这是「选择器 / 适配包」逻辑与真实浏览器之间唯一的接缝：
/// - `core` 里的纯逻辑只依赖本 trait；
/// - `services` 层用 CDP 实现它（每个方法一次 `Runtime.evaluate`，或批量）。
///
/// 约定：所有会抛 `SyntaxError` 的 DOM API（`querySelector*` / `matches` / `closest`）
/// 在这里返回 `Err(SelectorError)`，对应 TS 里被 `catch` 的分支。
pub trait PageDom {
    /// `document.querySelectorAll(sel)`，文档序。语法非法 → `Err`。
    fn query_all(&self, selector: &str) -> Result<Vec<ElRef>, SelectorError>;

    /// `el.matches(sel)`（含自身）。语法非法 → `Err`。
    fn matches(&self, el: ElRef, selector: &str) -> Result<bool, SelectorError>;

    /// `el.tagName.toLowerCase()`
    fn tag_name(&self, el: ElRef) -> String;

    /// `el.getAttribute(name)`；不存在 → `None`。
    fn attr(&self, el: ElRef, name: &str) -> Option<String>;

    /// `el.textContent`（含全部后代的文本，未 trim）。
    fn text_content(&self, el: ElRef) -> String;

    /// `el.parentElement`
    fn parent(&self, el: ElRef) -> Option<ElRef>;

    /// `el.children`（只含元素子节点，文档序）。
    fn children(&self, el: ElRef) -> Vec<ElRef>;

    /// `document.getElementById(id)`（重复 id 取第一个）。
    fn element_by_id(&self, id: &str) -> Option<ElRef>;

    /// `el.getBoundingClientRect()` 的宽高。
    fn bounding_rect(&self, el: ElRef) -> BoundingRect;

    /// `getComputedStyle(el)` 中可见性判定用到的两项。
    fn computed_style(&self, el: ElRef) -> ComputedStyle;

    /// `(el as HTMLInputElement).value ?? ''`
    fn input_value(&self, el: ElRef) -> String;

    /// `(el as HTMLButtonElement).disabled`
    fn is_disabled(&self, el: ElRef) -> bool;

    /// `document.title`
    fn title(&self) -> String;

    /* ----------------------------------------------------- 默认实现 */

    /// `document.querySelector(sel)`。
    fn query_first(&self, selector: &str) -> Result<Option<ElRef>, SelectorError> {
        Ok(self.query_all(selector)?.into_iter().next())
    }

    /// `el.hasAttribute(name)`
    fn has_attr(&self, el: ElRef, name: &str) -> bool {
        self.attr(el, name).is_some()
    }

    /// `el.classList`：按首次出现顺序去重。
    fn class_list(&self, el: ElRef) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for tok in self.attr(el, "class").unwrap_or_default().split_whitespace() {
            if !out.iter().any(|c| c == tok) {
                out.push(tok.to_string());
            }
        }
        out
    }

    /// `el.closest(sel)`（含自身）。
    fn closest(&self, el: ElRef, selector: &str) -> Result<Option<ElRef>, SelectorError> {
        let mut cur = Some(el);
        while let Some(c) = cur {
            if self.matches(c, selector)? {
                return Ok(Some(c));
            }
            cur = self.parent(c);
        }
        Ok(None)
    }

    /// 与 `adapters/types.ts` 的 `isVisible` 同一语义：
    /// rect 非零 + `display` / `visibility` 不是隐藏态；**不看 opacity**（0 透明但可点仍是坑）。
    fn is_visible(&self, el: ElRef) -> bool {
        let r = self.bounding_rect(el);
        if r.width <= 0.0 || r.height <= 0.0 {
            return false;
        }
        let st = self.computed_style(el);
        st.display != "none" && st.visibility != "hidden" && st.visibility != "collapse"
    }
}

/* --------------------------------------------------------- 工具 */

/// JS 的 `string.length`（UTF-16 码元数）。TS 里所有 `.length <= N` 的判断都按它算。
pub(crate) fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

const ESCAPE_CHARS: &[char] = &['\\', '.', '#', ':', '[', ']', '>', '+', '~', ' ', '"', '\''];

/// CSS.escape 的降级实现（部分阅卷页的精简环境里没有）。
///
/// 与 TS 一致只转义这 12 个字符；页面里若 `CSS.escape` 可用，注入脚本会优先用它。
pub fn css_escape_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if ESCAPE_CHARS.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

static RE_STABLE_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(css-|sc-|jsx-|styled-)").unwrap());
static RE_STABLE_HEX6: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[0-9a-f]{6,}").unwrap());
static RE_STABLE_HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z]+-[0-9a-f]{4,}$").unwrap());

/// 判断类名是否"稳定"（值得写进选择器）。
/// 排除 CSS-in-JS 与 styled-components 产物：它们形如 css-1a2b3c、sc-bdVaJa、含随机哈希。
pub fn is_stable_class(cls: &str) -> bool {
    if cls.is_empty() {
        return false;
    }
    if js_len(cls) > 40 {
        return false;
    }
    if RE_STABLE_PREFIX.is_match(cls) {
        return false;
    }
    if RE_STABLE_HEX6.is_match(cls) {
        return false;
    }
    if RE_STABLE_HASH.is_match(cls) {
        return false;
    }
    true
}

/// 语义化属性优先：这类属性由业务代码写死，最稳定。
///
/// 属性顺序与 TS 一致：`data-testid, data-test, data-id, name, aria-label, placeholder`。
pub fn attr_selector(dom: &dyn PageDom, el: ElRef) -> Option<String> {
    for attr in ["data-testid", "data-test", "data-id", "name", "aria-label", "placeholder"] {
        if let Some(v) = dom.attr(el, attr) {
            if !v.is_empty() && js_len(&v) <= 60 {
                return Some(format!("[{}=\"{}\"]", attr, v.replace('"', "\\\"")));
            }
        }
    }
    None
}

static RE_LEADING_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]").unwrap());

/// `el.id && !/^\d/.test(el.id) && el.id.length <= 80` —— 能当锚点 / 能写进 `#id` 的 id。
fn usable_id(dom: &dyn PageDom, el: ElRef) -> Option<String> {
    let id = dom.attr(el, "id")?;
    if id.is_empty() || js_len(&id) > 80 || RE_LEADING_DIGIT.is_match(&id) {
        return None;
    }
    Some(id)
}

/* --------------------------------------------------------- 生成 */

/// 对应 TS 的 `BuildSelectorOptions`。
///
/// TS 的 `doc?: Document` 在这里换成 [`Self::check_uniqueness`]：传 `false` 等价于
/// TS 里 `doc: undefined` —— 跳过所有"是否唯一命中"的检查，只按结构拼路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildSelectorOptions {
    /// 路径最大层数（TS 默认 6）
    pub max_depth: usize,
    /// 是否优先向上寻找"稳定祖先锚点"（带 id 的祖先）。TS 默认开启：
    /// 只在自己不唯一时才向上找，会生成 `b.deep` 这种看似简洁、实则脆弱的路径；
    /// 若能找到带 id 的祖先，改写为 `#anchor > b.deep` 显著更稳。
    pub prefer_ancestor_anchor: bool,
    /// 向上搜索锚点的最大层数（TS 默认 5；再深则 DOM 嵌套过深，收益递减）
    pub max_anchor_depth: usize,
    /// `false` = TS 传 `{ doc: undefined }`：不做唯一性检查。
    pub check_uniqueness: bool,
}

impl Default for BuildSelectorOptions {
    fn default() -> Self {
        Self {
            max_depth: 6,
            prefer_ancestor_anchor: true,
            max_anchor_depth: 5,
            check_uniqueness: true,
        }
    }
}

/// 从 [`el`] 生成一个稳定的 CSS 选择器。逐分支对应 TS 的 `buildSelector`。
///
/// 调用方负责保证 [`el`] 来自 [`dom`]。
pub fn build_selector(dom: &dyn PageDom, el: ElRef, opts: &BuildSelectorOptions) -> String {
    let max_depth = opts.max_depth;
    let prefer_anchor = opts.prefer_ancestor_anchor;
    let max_anchor_depth = opts.max_anchor_depth;

    // 选择器语法错误（多为转义问题）视为不唯一。
    let unique = |sel: &str| -> bool {
        if !opts.check_uniqueness {
            return false;
        }
        matches!(dom.query_all(sel), Ok(v) if v.len() == 1)
    };

    // 1) 自身 id 最优
    if let Some(id) = usable_id(dom, el) {
        let sel = format!("#{}", css_escape_ident(&id));
        if unique(&sel) {
            return sel;
        }
    }

    // 2) 向上找稳定祖先锚点：用较短路径拼成 `#anchor > 相对路径`
    if prefer_anchor {
        let mut anc = dom.parent(el);
        let mut up = 0usize;
        while let Some(a) = anc {
            if up >= max_anchor_depth {
                break;
            }
            if let Some(aid) = usable_id(dom, a) {
                if let Some(rel) = relative_path(dom, el, a, max_depth) {
                    let sel = format!("#{} > {}", css_escape_ident(&aid), rel);
                    if unique(&sel) {
                        return sel;
                    }
                }
                // 最近的可锚定祖先不成立，再往上收益有限
                break;
            }
            anc = dom.parent(a);
            up += 1;
        }
    }

    let mut parts: Vec<String> = Vec::new();
    let mut cur = Some(el);

    while let Some(c) = cur {
        if parts.len() >= max_depth {
            break;
        }
        let tag = dom.tag_name(c);

        if let Some(id) = usable_id(dom, c) {
            parts.insert(0, format!("#{}", css_escape_ident(&id)));
            break;
        }

        if let Some(by_attr) = attr_selector(dom, c) {
            parts.insert(0, format!("{}{}", tag, by_attr));
            let sel = parts.join(" > ");
            if unique(&sel) {
                return sel;
            }
            cur = dom.parent(c);
            continue;
        }

        let mut part = tag.clone();
        for cls in dom.class_list(c).into_iter().filter(|c| is_stable_class(c)).take(2) {
            part.push('.');
            part.push_str(&css_escape_ident(&cls));
        }

        if let Some(parent) = dom.parent(c) {
            let same_tag: Vec<ElRef> = dom
                .children(parent)
                .into_iter()
                .filter(|s| dom.tag_name(*s) == tag)
                .collect();
            if same_tag.len() > 1 {
                if let Some(idx) = same_tag.iter().position(|s| *s == c) {
                    part.push_str(&format!(":nth-of-type({})", idx + 1));
                }
            }
        }

        parts.insert(0, part);

        let sel = parts.join(" > ");
        if unique(&sel) {
            return sel;
        }

        cur = dom.parent(c);
    }

    if parts.is_empty() {
        dom.tag_name(el)
    } else {
        parts.join(" > ")
    }
}

/// 生成从 `root` 到 `el` 的相对路径（不含 `root` 自身），最多 `limit` 层。
/// 供 `#anchor > 相对路径` 使用。返回 `None` 表示层级超限或路径为空。
fn relative_path(dom: &dyn PageDom, el: ElRef, root: ElRef, limit: usize) -> Option<String> {
    let mut segs: Vec<String> = Vec::new();
    let mut cur = Some(el);

    while let Some(c) = cur {
        if c == root {
            break;
        }
        if segs.len() >= limit {
            return None;
        }
        let tag = dom.tag_name(c);

        let seg = if let Some(by_attr) = attr_selector(dom, c) {
            format!("{}{}", tag, by_attr)
        } else {
            let mut seg = tag.clone();
            for cls in dom.class_list(c).into_iter().filter(|c| is_stable_class(c)).take(2) {
                seg.push('.');
                seg.push_str(&css_escape_ident(&cls));
            }
            if let Some(parent) = dom.parent(c) {
                if parent != root {
                    let same_tag: Vec<ElRef> = dom
                        .children(parent)
                        .into_iter()
                        .filter(|s| dom.tag_name(*s) == tag)
                        .collect();
                    if same_tag.len() > 1 {
                        if let Some(idx) = same_tag.iter().position(|s| *s == c) {
                            seg.push_str(&format!(":nth-of-type({})", idx + 1));
                        }
                    }
                }
            }
            seg
        };

        segs.insert(0, seg);
        cur = dom.parent(c);
    }

    // 未到达 root，说明层级过深
    if cur != Some(root) {
        return None;
    }
    if segs.is_empty() {
        None
    } else {
        Some(segs.join(" > "))
    }
}

/* --------------------------------------------------- 结构指纹（R11） */

/// 判断选择器是否仍然唯一且能命中元素。
/// 用于 R11「平台页面结构变化」的检测（SPEC P2-11）。
///
/// `dom == None`（TS 里没有 `document`）→ `false`。
pub fn selector_still_valid(selector: &str, dom: Option<&dyn PageDom>) -> bool {
    match dom {
        Some(d) => matches!(d.query_all(selector), Ok(v) if v.len() == 1),
        None => false,
    }
}

/// 页面结构指纹 —— 对应 SPEC P2-11 / 调研 R11。
///
/// 只对**拾取到的关键元素**（分数框、提交按钮）取指纹，而不是整页 DOM：
/// 整页指纹在含时间戳、随机 id 的页面上会频繁误报"结构已变"。
///
/// 指纹内容：关键元素的选择器 + tagName + type + 关键属性。
/// 键按 [`BTreeMap`] 的键序输出，等价于 TS 的 `Object.keys(selectors).sort()`。
///
/// `dom == None` → 空串（与 TS 一致）。
pub fn structure_fingerprint(
    selectors: &BTreeMap<String, Option<String>>,
    dom: Option<&dyn PageDom>,
) -> String {
    let Some(dom) = dom else {
        return String::new();
    };
    let mut bits: Vec<String> = Vec::new();
    for (key, sel) in selectors {
        // 选择器非法时 query_first 返回 Err，与 TS 的 catch → null 同义
        let el = match sel {
            Some(s) => dom.query_first(s).unwrap_or(None),
            None => None,
        };
        let Some(el) = el else {
            bits.push(format!("{}:MISSING", key));
            continue;
        };
        let attrs = ["type", "name", "data-testid", "id"]
            .iter()
            .map(|a| format!("{}={}", a, dom.attr(el, a).unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(",");
        bits.push(format!("{}:{}|{}", key, dom.tag_name(el), attrs));
    }
    bits.join(";")
}

/* --------------------------------------------------- 页面脚本（CDP 注入） */

/// 页面侧的选择器工具库，逐函数翻译自 `selector.ts`（去掉类型标注，逻辑不变）。
///
/// 各注入脚本在编译期用 [`concat!`] 把它拼进去，所以每个脚本都是自包含的一段表达式，
/// 不依赖页面上是否已注入过别的东西。
macro_rules! page_selector_lib {
    () => {
        r##"
  const ESCAPE_MAP = {
    '\\': '\\\\', '.': '\\.', '#': '\\#', ':': '\\:', '[': '\\[', ']': '\\]', '>': '\\>',
    '+': '\\+', '~': '\\~', ' ': '\\ ', '"': '\\"', "'": "\\'",
  };
  function cssEscapeIdent(s) {
    if (typeof CSS !== 'undefined' && typeof CSS.escape === 'function') return CSS.escape(s);
    return s.replace(/[\\.#:\[\]>+~ "']/g, (c) => ESCAPE_MAP[c] ?? c);
  }
  function isStableClass(cls) {
    if (!cls) return false;
    if (cls.length > 40) return false;
    if (/^(css-|sc-|jsx-|styled-)/i.test(cls)) return false;
    if (/[0-9a-f]{6,}/i.test(cls)) return false;
    if (/^[a-z]+-[0-9a-f]{4,}$/i.test(cls)) return false;
    return true;
  }
  function attrSelector(el) {
    const attrs = ['data-testid', 'data-test', 'data-id', 'name', 'aria-label', 'placeholder'];
    for (const attr of attrs) {
      const v = el.getAttribute(attr);
      if (v && v.length <= 60) return `[${attr}="${v.replace(/"/g, '\\"')}"]`;
    }
    return null;
  }
  function relativePath(el, root, limit) {
    const segs = [];
    let cur = el;
    while (cur && cur !== root) {
      if (segs.length >= limit) return null;
      const tag = cur.tagName.toLowerCase();
      const byAttr = attrSelector(cur);
      let seg;
      if (byAttr) {
        seg = `${tag}${byAttr}`;
      } else {
        const stable = Array.from(cur.classList).filter(isStableClass).slice(0, 2);
        seg = tag + stable.map((c) => `.${cssEscapeIdent(c)}`).join('');
        const parent = cur.parentElement;
        if (parent && parent !== root) {
          const sameTag = Array.from(parent.children).filter((c) => c.tagName === cur.tagName);
          if (sameTag.length > 1) seg += `:nth-of-type(${sameTag.indexOf(cur) + 1})`;
        }
      }
      segs.unshift(seg);
      cur = cur.parentElement;
    }
    if (cur !== root) return null;
    return segs.length ? segs.join(' > ') : null;
  }
  function buildSelector(el, opts = {}) {
    const doc = opts.doc ?? (typeof document !== 'undefined' ? document : undefined);
    const maxDepth = opts.maxDepth ?? 6;
    const preferAnchor = opts.preferAncestorAnchor ?? true;
    const maxAnchorDepth = opts.maxAnchorDepth ?? 5;
    const unique = (sel) => {
      if (!doc) return false;
      try {
        return doc.querySelectorAll(sel).length === 1;
      } catch {
        return false;
      }
    };
    if (el.id && !/^\d/.test(el.id) && el.id.length <= 80) {
      const sel = `#${cssEscapeIdent(el.id)}`;
      if (unique(sel)) return sel;
    }
    if (preferAnchor) {
      let anc = el.parentElement;
      let up = 0;
      while (anc && up < maxAnchorDepth) {
        if (anc.id && !/^\d/.test(anc.id) && anc.id.length <= 80) {
          const rel = relativePath(el, anc, maxDepth);
          if (rel) {
            const sel = `#${cssEscapeIdent(anc.id)} > ${rel}`;
            if (unique(sel)) return sel;
          }
          break;
        }
        anc = anc.parentElement;
        up++;
      }
    }
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && parts.length < maxDepth) {
      const tag = cur.tagName.toLowerCase();
      if (cur.id && !/^\d/.test(cur.id) && cur.id.length <= 80) {
        parts.unshift(`#${cssEscapeIdent(cur.id)}`);
        break;
      }
      const byAttr = attrSelector(cur);
      if (byAttr) {
        parts.unshift(`${tag}${byAttr}`);
        const sel = parts.join(' > ');
        if (unique(sel)) return sel;
        cur = cur.parentElement;
        continue;
      }
      const stableClasses = Array.from(cur.classList).filter(isStableClass).slice(0, 2);
      let part = tag + stableClasses.map((c) => `.${cssEscapeIdent(c)}`).join('');
      const parent = cur.parentElement;
      if (parent) {
        const sameTag = Array.from(parent.children).filter((c) => c.tagName === cur.tagName);
        if (sameTag.length > 1) part += `:nth-of-type(${sameTag.indexOf(cur) + 1})`;
      }
      parts.unshift(part);
      const sel = parts.join(' > ');
      if (unique(sel)) return sel;
      cur = parent;
    }
    return parts.join(' > ') || el.tagName.toLowerCase();
  }
  function selectorStillValid(selector, doc) {
    const d = doc ?? (typeof document !== 'undefined' ? document : undefined);
    if (!d) return false;
    try {
      return d.querySelectorAll(selector).length === 1;
    } catch {
      return false;
    }
  }
  function structureFingerprint(selectors, doc) {
    const d = doc ?? (typeof document !== 'undefined' ? document : undefined);
    if (!d) return '';
    const bits = [];
    for (const key of Object.keys(selectors).sort()) {
      const sel = selectors[key];
      let el = null;
      try {
        el = sel ? d.querySelector(sel) : null;
      } catch {
        el = null;
      }
      if (!el) {
        bits.push(`${key}:MISSING`);
        continue;
      }
      const attrs = ['type', 'name', 'data-testid', 'id']
        .map((a) => `${a}=${el.getAttribute(a) ?? ''}`)
        .join(',');
      bits.push(`${key}:${el.tagName.toLowerCase()}|${attrs}`);
    }
    return bits.join(';');
  }
"##
    };
}

/// 页面侧 `buildSelector(el, opts)`：一个函数表达式 `((el, opts) => { ... })`。
///
/// 用 [`build_selector_script`] 拼出可直接 `Runtime.evaluate` 的表达式。
pub const BUILD_SELECTOR_SCRIPT: &str = concat!(
    "((el, opts) => {",
    page_selector_lib!(),
    "\n  return buildSelector(el, opts);\n})"
);

/// 页面侧 `structureFingerprint(selectors)`，选择器以 JSON 对象形式嵌在脚本里
/// （占位符 `__SELECTORS_JSON__`，用 [`structure_fingerprint_script`] 替换）。
///
/// 回传值就是指纹字符串，可直接交给 `picker::detect_drift` 比对。
pub const STRUCTURE_FINGERPRINT_SCRIPT: &str = concat!(
    "((__selectors) => {",
    page_selector_lib!(),
    "\n  return structureFingerprint(__selectors, typeof document !== 'undefined' ? document : undefined);\n})(__SELECTORS_JSON__)"
);

/// 页面侧 `selectorStillValid(selector)`（占位符 `__SELECTOR_JSON__`）。
pub const SELECTOR_STILL_VALID_SCRIPT: &str = concat!(
    "((__selector) => {",
    page_selector_lib!(),
    "\n  return selectorStillValid(__selector, typeof document !== 'undefined' ? document : undefined);\n})(__SELECTOR_JSON__)"
);

/// 把 [`BUILD_SELECTOR_SCRIPT`] 与元素表达式、选项拼成可求值的表达式。
///
/// `el_expr` 是在页面里求值为一个 `Element` 的 JS 表达式（如 `document.elementFromPoint(x, y)`
/// 或 `'hover'` 目标）。
pub fn build_selector_script(el_expr: &str, opts: &BuildSelectorOptions) -> String {
    let opts_js = if opts.check_uniqueness {
        format!(
            "{{maxDepth:{},preferAncestorAnchor:{},maxAnchorDepth:{}}}",
            opts.max_depth, opts.prefer_ancestor_anchor, opts.max_anchor_depth
        )
    } else {
        // 对应 TS 传 { doc: undefined }：页面里也不做唯一性检查
        format!(
            "{{doc:undefined,maxDepth:{},preferAncestorAnchor:{},maxAnchorDepth:{}}}",
            opts.max_depth, opts.prefer_ancestor_anchor, opts.max_anchor_depth
        )
    };
    format!("{}({}, {})", BUILD_SELECTOR_SCRIPT, el_expr, opts_js)
}

/// 把 [`STRUCTURE_FINGERPRINT_SCRIPT`] 的选择器占位符换成真实的 JSON 对象字面量。
///
/// `selectors_json` 必须是 `{ "scoreInput": "#x", "submitButton": null, ... }` 形状的 JSON 文本；
/// 值为 `null` 的键会被记为 `MISSING`（与 TS 一致）。
pub fn structure_fingerprint_script(selectors_json: &str) -> String {
    STRUCTURE_FINGERPRINT_SCRIPT.replace("__SELECTORS_JSON__", selectors_json)
}

/// 把 [`SELECTOR_STILL_VALID_SCRIPT`] 的选择器占位符换成 JSON 字符串字面量（带引号）。
pub fn selector_still_valid_script(selector: &str) -> String {
    let json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    SELECTOR_STILL_VALID_SCRIPT.replace("__SELECTOR_JSON__", &json)
}

/* --------------------------------------------------------- 测试 */

// ⚠ 这组测试依赖一个尚未写出的迷你 DOM 夹具（`adapters::testdom::MiniDom` 与 tests/fixtures 下的页面），
// 在夹具补齐前先不参与编译。生产代码（1–694 行）已通过 `cargo check`；见 MIGRATION.md 的未决项。
#[cfg(any())]
mod tests {
    use super::*;
    use crate::core::adapters::testdom::MiniDom;

    const PLAIN_DOM: &str = include_str!("../../../tests/fixtures/plain-dom.html");
    const PARENT_IFRAME: &str = include_str!("../../../tests/fixtures/parent-iframe.html");
    const CHILD_FRAME: &str = include_str!("../../../tests/fixtures/child-frame.html");
    const CANVAS_ONLY: &str = include_str!("../../../tests/fixtures/canvas-only.html");

    fn mount(html: &str) -> MiniDom {
        MiniDom::parse(html)
    }

    fn sel(dom: &MiniDom, selector: &str) -> ElRef {
        dom.query_first(selector).unwrap().unwrap_or_else(|| panic!("夹具里找不到 {}", selector))
    }

    fn sels(pairs: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.map(|s| s.to_string()))).collect()
    }

    /* ------------------------------------------------------------ 纯函数 */

    #[test]
    fn css_escape_ident_转义_css_特殊字符() {
        assert!(css_escape_ident("a.b#c").contains('\\'));
        assert_eq!(css_escape_ident("normal-id"), "normal-id");
    }

    #[test]
    fn css_escape_ident_对纯字母数字不引入多余转义() {
        assert_eq!(css_escape_ident("scoreInput"), "scoreInput");
    }

    #[test]
    fn is_stable_class_接受语义化类名() {
        for c in ["score-input", "submit-btn", "questionRegion", "answer"] {
            assert!(is_stable_class(c), "{}", c);
        }
    }

    #[test]
    fn is_stable_class_拒绝_css_in_js_与_styled_components_产物() {
        for c in ["css-1a2b3c", "sc-bdVaJa", "jsx-123456", "styled-abc"] {
            assert!(!is_stable_class(c), "{}", c);
        }
    }

    #[test]
    fn is_stable_class_拒绝含长十六进制片段的类名() {
        // 平台发版后这些类名会变，写进选择器比不用还糟
        assert!(!is_stable_class("btn-a1b2c3d4"));
        assert!(!is_stable_class("x-deadbeef99"));
    }

    #[test]
    fn is_stable_class_拒绝超长类名与空值() {
        assert!(!is_stable_class(&"a".repeat(41)));
        assert!(!is_stable_class(""));
    }

    #[test]
    fn attr_selector_优先取_data_testid() {
        let dom = mount(PLAIN_DOM);
        let el = sel(&dom, r#"[data-testid="submit"]"#);
        assert_eq!(attr_selector(&dom, el), Some(r#"[data-testid="submit"]"#.to_string()));
    }

    #[test]
    fn attr_selector_无语义属性时返回_none() {
        let dom = mount(PLAIN_DOM);
        let el = sel(&dom, ".qimg");
        // qimg 只有 class，没有白名单属性
        assert_eq!(attr_selector(&dom, el), None);
    }

    #[test]
    fn attr_selector_转义属性值中的双引号_避免选择器语法错误() {
        let mut dom = mount("<div></div>");
        let el = sel(&dom, "div");
        dom.set_attr(el, "data-testid", "a\"b");
        assert_eq!(attr_selector(&dom, el), Some(r#"[data-testid="a\"b"]"#.to_string()));
    }

    /* ------------------------------------------------- 真实夹具页验证 */

    #[test]
    fn build_selector_有_id_的元素直接用_id() {
        let dom = mount(PLAIN_DOM);
        let el = sel(&dom, "#score-input");
        assert_eq!(build_selector(&dom, el, &BuildSelectorOptions::default()), "#score-input");
    }

    #[test]
    fn build_selector_提交按钮可稳定定位_id_优先于属性() {
        let dom = mount(PLAIN_DOM);
        let el = sel(&dom, "#submit-btn");
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        // 设计上自身 id 优先于属性；两者都是稳定锚点，此处接受任一
        assert!(s == "#submit-btn" || s.contains("data-testid=\"submit\""), "{}", s);
        assert!(selector_still_valid(&s, Some(&dom)));
        assert_eq!(dom.query_first(&s).unwrap(), Some(el));
    }

    #[test]
    fn build_selector_无_id_无语义属性的元素生成可用路径() {
        let dom = mount(PLAIN_DOM);
        let el = sel(&dom, ".qimg");
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert!(s.contains("qimg"), "{}", s);
        assert!(selector_still_valid(&s, Some(&dom)));
    }

    #[test]
    fn build_selector_题目区域可被唯一命中() {
        let dom = mount(PLAIN_DOM);
        let el = dom.element_by_id("question-region").unwrap();
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert_eq!(dom.query_all(&s).unwrap().len(), 1);
    }

    #[test]
    fn build_selector_iframe_元素本身可生成选择器() {
        let dom = mount(PARENT_IFRAME);
        let el = dom.element_by_id("score-frame").unwrap();
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert_eq!(dom.query_all(&s).unwrap().len(), 1);
    }

    #[test]
    fn build_selector_iframe_的_src_指向子页夹具() {
        let dom = mount(PARENT_IFRAME);
        let el = dom.element_by_id("score-frame").unwrap();
        // 跨域配置靠 origin 区分，此处只断言结构
        assert!(dom.attr(el, "src").unwrap().contains("child-frame.html"));
    }

    #[test]
    fn build_selector_父页内不存在分数输入框_证明必须穿透_iframe() {
        // 这是本组测试最重要的一条断言：跨域 iframe 场景下，父页 querySelector
        // 永远找不到分数框，只有经 CDP 进入对应 frame target 才行。
        let dom = mount(PARENT_IFRAME);
        assert_eq!(dom.query_first("#frame-score-input").unwrap(), None);
        assert!(dom.query_all("input").unwrap().is_empty());
    }

    #[test]
    fn build_selector_帧偏移测量所需的目标存在() {
        let dom = mount(PARENT_IFRAME);
        assert!(dom.element_by_id("frame-offset").is_some());
        assert!(dom.element_by_id("score-frame").is_some());
    }

    #[test]
    fn build_selector_帧内分数框可用_id_定位() {
        let dom = mount(CHILD_FRAME);
        let el = dom.element_by_id("frame-score-input").unwrap();
        assert_eq!(build_selector(&dom, el, &BuildSelectorOptions::default()), "#frame-score-input");
    }

    #[test]
    fn build_selector_帧内提交按钮可定位() {
        let dom = mount(CHILD_FRAME);
        let el = dom.element_by_id("frame-submit-btn").unwrap();
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        // 设计上自身 id 优先于属性；两者都是稳定锚点，此处接受任一
        assert!(
            s == "#frame-submit-btn" || s.contains("data-testid=\"frame-submit\""),
            "{}",
            s
        );
        assert!(selector_still_valid(&s, Some(&dom)));
        assert_eq!(dom.query_first(&s).unwrap(), Some(el));
    }

    #[test]
    fn build_selector_canvas_页面内没有任何_input_textarea_证明只能用坐标模式() {
        // SPEC F1.3 描述的场景：Canvas 渲染平台无法用元素拾取。
        // 这条断言保证夹具页真的复现了该形态，否则元素拾取测试会假通过。
        let dom = mount(CANVAS_ONLY);
        assert!(dom.query_all("input, textarea").unwrap().is_empty());
        assert!(dom.query_all("button").unwrap().is_empty());
    }

    #[test]
    fn build_selector_canvas_元素可定位() {
        // 但只能用于取整体偏移，不能作为填分目标
        let dom = mount(CANVAS_ONLY);
        let el = dom.element_by_id("stage").unwrap();
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert!(selector_still_valid(&s, Some(&dom)));
    }

    #[test]
    fn build_selector_canvas_尺寸与坐标系可用于算点击目标() {
        let dom = mount(CANVAS_ONLY);
        let cv = dom.element_by_id("stage").unwrap();
        assert_eq!(dom.attr(cv, "width").unwrap().parse::<i64>().unwrap(), 720);
        assert_eq!(dom.attr(cv, "height").unwrap().parse::<i64>().unwrap(), 300);
    }

    /* --------------------------------------------------------- 鲁棒性 */

    #[test]
    fn build_selector_优先取近祖先的_id_作为锚点() {
        // 即使 `b.deep` 自身已唯一，也应改写成锚点形式，
        // 否则平台一改 CSS 类名选择器就失效（见 BuildSelectorOptions::prefer_ancestor_anchor）
        let dom = mount(
            "<body><div id=\"anchor\"><section><span><b class=\"deep\">目标</b></span></section></div></body>",
        );
        let el = sel(&dom, ".deep");
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert!(s.contains("#anchor"), "{}", s);
        assert!(s.split(" > ").count() <= 5, "{}", s);
        assert!(selector_still_valid(&s, Some(&dom)));
        assert_eq!(dom.query_first(&s).unwrap(), Some(el));
    }

    #[test]
    fn build_selector_找不到稳定祖先锚点时退回普通路径() {
        let dom = mount("<body><div class=\"wrap\"><b class=\"deep\">目标</b></div></body>");
        let el = sel(&dom, ".deep");
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert!(!s.contains('#'), "{}", s);
        assert!(s.contains("deep"), "{}", s);
        assert!(selector_still_valid(&s, Some(&dom)));
    }

    #[test]
    fn build_selector_可用_prefer_ancestor_anchor_false_关闭锚点优先() {
        let dom = mount("<body><div id=\"anchor\"><b class=\"deep\">目标</b></div></body>");
        let el = sel(&dom, ".deep");
        let with_anchor = build_selector(&dom, el, &BuildSelectorOptions::default());
        let without_anchor = build_selector(
            &dom,
            el,
            &BuildSelectorOptions {
                prefer_ancestor_anchor: false,
                ..BuildSelectorOptions::default()
            },
        );
        assert!(with_anchor.contains("#anchor"), "{}", with_anchor);
        assert!(!without_anchor.contains("#anchor"), "{}", without_anchor);
    }

    #[test]
    fn build_selector_同级同标签时补_nth_of_type_以保证唯一() {
        let dom = mount("<body><div class=\"wrap\"><p>一</p><p>二</p><p>三</p></div></body>");
        let ps = dom.query_all("p").unwrap();
        let s = build_selector(&dom, ps[2], &BuildSelectorOptions::default());
        assert!(s.contains("nth-of-type"), "{}", s);
        assert!(selector_still_valid(&s, Some(&dom)));
        assert_eq!(dom.text_content(dom.query_first(&s).unwrap().unwrap()), "三");
    }

    #[test]
    fn build_selector_忽略哈希类名_改用结构路径() {
        let dom = mount("<body><div class=\"css-1a2b3c\"><span id=\"real\">x</span></div></body>");
        let el = sel(&dom, "#real");
        assert_eq!(build_selector(&dom, el, &BuildSelectorOptions::default()), "#real");
    }

    #[test]
    fn build_selector_数字开头的_id_不作为锚点() {
        // 非法 CSS 标识符
        let dom = mount("<body><div id=\"123abc\"><i class=\"inner\">y</i></div></body>");
        let el = sel(&dom, ".inner");
        let s = build_selector(&dom, el, &BuildSelectorOptions::default());
        assert!(!s.starts_with("#123abc"), "{}", s);
        assert!(selector_still_valid(&s, Some(&dom)));
    }

    #[test]
    fn build_selector_无_document_可用时不抛异常() {
        // 降级场景：对应 TS 传 { doc: undefined }
        let dom = mount("<body><div id=\"solo\"><span class=\"x\">z</span></div></body>");
        let el = sel(&dom, ".x");
        let s = build_selector(
            &dom,
            el,
            &BuildSelectorOptions {
                check_uniqueness: false,
                ..BuildSelectorOptions::default()
            },
        );
        assert!(!s.is_empty());
    }

    /* ----------------------------------------------- 结构指纹（R11） */

    #[test]
    fn structure_fingerprint_同一页面两次取值一致() {
        let dom = mount(PLAIN_DOM);
        let s = sels(&[
            ("scoreInput", Some("#score-input")),
            ("submitButton", Some("[data-testid=\"submit\"]")),
        ]);
        assert_eq!(
            structure_fingerprint(&s, Some(&dom)),
            structure_fingerprint(&s, Some(&dom))
        );
    }

    #[test]
    fn structure_fingerprint_元素消失时指纹变化() {
        // 应触发暂停并要求重拾
        let dom = mount(PLAIN_DOM);
        let good = structure_fingerprint(&sels(&[("scoreInput", Some("#score-input"))]), Some(&dom));
        let bad = structure_fingerprint(&sels(&[("scoreInput", Some("#not-exist"))]), Some(&dom));
        assert_ne!(good, bad);
        assert!(bad.contains("MISSING"), "{}", bad);
    }

    #[test]
    fn structure_fingerprint_关键属性变化时指纹变化() {
        let mut dom = mount(PLAIN_DOM);
        let s = sels(&[("scoreInput", Some("#score-input"))]);
        let before = structure_fingerprint(&s, Some(&dom));
        let input = dom.element_by_id("score-input").unwrap();
        dom.set_attr(input, "type", "text");
        let after = structure_fingerprint(&s, Some(&dom));
        assert_ne!(before, after);
    }

    #[test]
    fn structure_fingerprint_选择器非法时不抛异常_标记为_missing() {
        let dom = mount(PLAIN_DOM);
        let out = structure_fingerprint(&sels(&[("x", Some("???"))]), Some(&dom));
        assert!(out.contains("MISSING"), "{}", out);
    }

    #[test]
    fn structure_fingerprint_无_dom_时返回空串() {
        assert_eq!(structure_fingerprint(&sels(&[("x", Some("#a"))]), None), "");
    }

    #[test]
    fn structure_fingerprint_键按键名排序输出() {
        let dom = mount(PLAIN_DOM);
        let a = structure_fingerprint(
            &sels(&[("submitButton", Some("#submit-btn")), ("scoreInput", Some("#score-input"))]),
            Some(&dom),
        );
        // scoreInput 排在 submitButton 之前，与 TS 的 Object.keys().sort() 一致
        let pos_input = a.find("scoreInput:").unwrap();
        let pos_submit = a.find("submitButton:").unwrap();
        assert!(pos_input < pos_submit, "{}", a);
        // 属性顺序固定为 type,name,data-testid,id
        assert!(a.contains("scoreInput:input|type=number,name=,data-testid=,id=score-input"), "{}", a);
    }

    #[test]
    fn selector_still_valid_唯一命中为_true_多命中为_false() {
        let dom = mount(PLAIN_DOM);
        assert!(selector_still_valid("#score-input", Some(&dom)));
        assert!(selector_still_valid("input", Some(&dom))); // 本页仅 1 个 input
        assert!(!selector_still_valid("#missing", Some(&dom)));
    }

    #[test]
    fn selector_still_valid_非法选择器返回_false_而非抛异常() {
        let dom = mount(PLAIN_DOM);
        assert!(!selector_still_valid(":::bad", Some(&dom)));
        assert!(!selector_still_valid("button:has-text(\"提交\")", Some(&dom)));
    }

    #[test]
    fn selector_still_valid_无_dom_时返回_false() {
        assert!(!selector_still_valid("#score-input", None));
    }

    /* --------------------------------------------------- 页面脚本 */

    #[test]
    fn page_scripts_自包含且只读() {
        for script in [
            BUILD_SELECTOR_SCRIPT,
            STRUCTURE_FINGERPRINT_SCRIPT,
            SELECTOR_STILL_VALID_SCRIPT,
        ] {
            // 每个脚本都把工具库整个拼进去了，不依赖页面已有任何全局
            for name in [
                "function cssEscapeIdent(",
                "function isStableClass(",
                "function attrSelector(",
                "function relativePath(",
                "function buildSelector(",
                "function selectorStillValid(",
                "function structureFingerprint(",
            ] {
                assert!(script.contains(name), "{} 缺 {}", &script[..20], name);
            }
            // 只读：不得出现点击、赋值、输入派发
            for bad in ["click(", "insertText", ".value =", "dispatchEvent", "focus("] {
                assert!(!script.contains(bad), "脚本出现了 {}", bad);
            }
        }
    }

    #[test]
    fn build_selector_script_拼出可求值表达式() {
        let expr = build_selector_script("document.elementFromPoint(10, 20)", &BuildSelectorOptions::default());
        assert!(expr.starts_with("((el, opts) => {"), "{}", &expr[..40]);
        assert!(expr.ends_with("})(document.elementFromPoint(10, 20), {maxDepth:6,preferAncestorAnchor:true,maxAnchorDepth:5})"));
        let expr = build_selector_script(
            "el",
            &BuildSelectorOptions {
                check_uniqueness: false,
                ..BuildSelectorOptions::default()
            },
        );
        assert!(expr.ends_with("})(el, {doc:undefined,maxDepth:6,preferAncestorAnchor:true,maxAnchorDepth:5})"));
    }

    #[test]
    fn structure_fingerprint_script_替换选择器占位符() {
        let json = serde_json::to_string(&sels(&[("scoreInput", Some("#score-input"))])).unwrap();
        let script = structure_fingerprint_script(&json);
        assert!(!script.contains("__SELECTORS_JSON__"));
        assert!(script.ends_with("})({\"scoreInput\":\"#score-input\"})"));
    }

    #[test]
    fn selector_still_valid_script_选择器以_json_字符串嵌入() {
        let script = selector_still_valid_script("#a\"b");
        assert!(script.ends_with("})(\"#a\\\"b\")"), "{}", &script[script.len() - 20..]);
    }
}
