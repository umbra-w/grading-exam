//! 浏览器阅卷的后台工作线程：持有系统 Chrome/Edge 进程与 CDP 客户端，
//! UI 通过 channel 发命令、收事件。
//!
//! 与 Electron 版的差异：阅卷平台页运行在**用户自己的 Chrome/Edge** 里，
//! 而不是嵌入的 Electron BrowserWindow。好处是登录态、证书、平台兼容性
//! 与真实浏览器一致；代价是跨域 OOPIF 的元素拾取目前只支持顶层文档
//! （测试/真机验证前请勿假设它能穿透跨域 iframe —— 界面会如实标注）。

use crate::model::*;
use crate::services::cdp;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Child;
use std::sync::mpsc;
use std::time::Duration;

pub enum BrowserCommand {
    Open { url: String, kernel: BrowserKernel },
    Close,
    Navigate(String),
    StartPick(PickKind),
    CancelPick,
    PollPick,
    /// 坐标模式：给定视口 CSS 像素下的矩形（中心点 + 宽高）作为拾取结果
    Coordinate { kind: PickKind, x: f64, y: f64, w: f64, h: f64 },
    Screenshot { clip: Option<(f64, f64, f64, f64)> },
    /// 截取当前整个视口，并带回视口的 CSS 尺寸，供「在截图上点选坐标」使用
    ViewportShot,
    /// 把保存过的拾取配置恢复到浏览器线程（打开页面后自动恢复）
    SetPicks { picks: std::collections::HashMap<PickKind, PickResult> },
    Eval { expr: String },
    FocusSelector(String),
    InsertText(String),
    /// 聚焦分数输入框 → Input.insertText → 回读 input.value（一步完成，避免事件串线）
    FillScore { selector: String, text: String },
    /// 同 FillScore，但按坐标聚焦：用于拾取结果来自「在截图上点选」、没有选择器的情况
    FillScoreAt { x: f64, y: f64, text: String },
    ClickSelector(String),
    /// 按坐标点击（坐标模式的提交按钮）
    ClickAt { x: f64, y: f64 },
    PressKey(String),
    /// 提交闸门预检：在指定点做 elementFromPoint，回报命中的标签、id、以及是否就是提交按钮。
    /// `selector` 有值时按选择器取元素中心；否则按坐标取点。提交按钮同样可用选择器或坐标描述。
    ProbePoint { selector: Option<String>, x: f64, y: f64, submit_selector: Option<String>, submit_x: f64, submit_y: f64 },
    /// 填分后失焦，再按选择器（或坐标处的输入框）读回值。`value` 为 None 表示读不到。
    BlurReadback { selector: Option<String>, x: f64, y: f64 },
    /// 查询提交按钮是否处于禁用态。
    ButtonState { selector: Option<String>, x: f64, y: f64 },
    /// 计算页面关键元素的结构指纹，供改版检测比对。
    Fingerprint { selectors_json: String },
}

#[derive(Debug, Clone)]
pub enum BrowserEvent {
    Opened { ok: bool, error: Option<String>, url: String, kernel: BrowserKernel },
    Closed,
    State(BrowserStateSnapshot),
    Pick(PickResult),
    Navigated { ok: bool, url: String, error: Option<String> },
    Screenshot { ok: bool, base64: Option<String>, error: Option<String> },
    ViewportShot { ok: bool, base64: Option<String>, vw: f64, vh: f64, error: Option<String> },
    Eval { value: Option<Value>, error: Option<String> },
    Probe { ok: bool, hit_tag: Option<String>, hit_id: Option<String>, hit_is_submit: bool, error: Option<String> },
    Readback { value: Option<String>, found: bool },
    ButtonState { found: bool, disabled: bool },
    Fingerprint { value: Option<String>, error: Option<String> },
    Log(String),
}

pub struct BrowserHandle {
    cmd_tx: mpsc::Sender<BrowserCommand>,
    event_rx: mpsc::Receiver<BrowserEvent>,
    pub alive: bool,
}

impl BrowserHandle {
    pub fn new(data_dir: PathBuf) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<BrowserCommand>();
        let (event_tx, event_rx) = mpsc::channel::<BrowserEvent>();
        std::thread::Builder::new()
            .name("cdp-worker".into())
            .spawn(move || worker(cmd_rx, event_tx, data_dir))
            .expect("无法启动浏览器工作线程");
        Self { cmd_tx, event_rx, alive: true }
    }
    pub fn send(&self, cmd: BrowserCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
    pub fn try_recv(&self) -> Option<BrowserEvent> {
        self.event_rx.try_recv().ok()
    }
}

struct Session {
    child: Child,
    client: cdp::CdpClient,
}

fn pick_kind_js(kind: PickKind) -> &'static str {
    match kind {
        PickKind::QuestionRegion => "questionRegion",
        PickKind::ScoreInput => "scoreInput",
        PickKind::SubmitButton => "submitButton",
    }
}

/// 注入到阅卷页的拾取脚本：高亮悬停元素、拦截一次点击、生成选择器并给出
/// 顶层层级坐标。只装一次（重复调用安全）。Esc 取消当前拾取。
///
/// 选择器策略（与 Electron 版 locator 优先级同思路，取可实现子集）：
/// 唯一 id > name > data-testid > aria-label > 稳定 class > 完整 CSS 路径。
pub const PICKER_INSTALL_JS: &str = r#"
(() => {
  if (window.__gePick && window.__gePick.installed) return true;
  const st = window.__gePick = { installed: true, active: false, kind: null, result: null };
  const box = document.createElement('div');
  box.id = '__ge_pick_box__';
  box.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #2563eb;background:rgba(37,99,235,.12);border-radius:4px;display:none;box-sizing:border-box;';
  const tagBox = document.createElement('div');
  tagBox.style.cssText = 'position:fixed;pointer-events:none;z-index:2147483647;background:#2563eb;color:#fff;font:12px/1.4 sans-serif;padding:1px 6px;border-radius:3px;display:none;white-space:nowrap;';
  const attach = () => { try { document.documentElement.appendChild(box); document.documentElement.appendChild(tagBox); } catch (e) {} };
  if (document.documentElement) attach(); else document.addEventListener('DOMContentLoaded', attach, { once: true });
  function esc(s) { try { return CSS.escape(s); } catch (e) { return String(s).replace(/[^a-zA-Z0-9_-]/g, '\\$&'); } }
  function uniq(sel) { try { return document.querySelectorAll(sel).length === 1; } catch (e) { return false; } }
  function looksDynamic(v) { return !v || /[0-9a-f]{8,}|^[0-9]+$|^:/.test(v); }
  function stableClasses(el) {
    return Array.from(el.classList || []).filter(c => c && c.length > 1 && !/^(active|hover|focus|selected|open|show|hidden|ng-|css-|sc-)/.test(c) && !/[0-9a-f]{6,}/.test(c) && !/^[a-z0-9]{7,}$/.test(c));
  }
  function buildSelector(el) {
    if (!el || el.nodeType !== 1) return '';
    const tag = el.tagName.toLowerCase();
    if (el.id && !looksDynamic(el.id)) { const s = '#' + esc(el.id); if (uniq(s)) return s; }
    for (const attr of ['data-testid', 'name', 'aria-label', 'placeholder']) {
      const v = el.getAttribute && el.getAttribute(attr);
      if (v && v.length < 60) { const s = tag + '[' + attr + '="' + String(v).replace(/"/g, '\\"') + '"]'; if (uniq(s)) return s; }
    }
    const cls = stableClasses(el).slice(0, 2);
    if (cls.length) { const s = tag + '.' + cls.map(esc).join('.'); if (uniq(s)) return s; }
    const parts = []; let cur = el; let guard = 0;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && guard++ < 8) {
      let part = cur.tagName.toLowerCase();
      if (cur.id && !looksDynamic(cur.id)) { part = '#' + esc(cur.id); parts.unshift(part); break; }
      const cs = stableClasses(cur).slice(0, 1);
      if (cs.length) part += '.' + esc(cs[0]);
      const parent = cur.parentElement;
      if (parent) {
        const sibs = Array.from(parent.children).filter(x => x.tagName === cur.tagName);
        if (sibs.length > 1) part += ':nth-of-type(' + (sibs.indexOf(cur) + 1) + ')';
      }
      parts.unshift(part);
      if (uniq(parts.join(' > '))) break;
      cur = cur.parentElement;
    }
    return parts.join(' > ');
  }
  function highlight(el) {
    if (!el || el === box || el === tagBox) return;
    const r = el.getBoundingClientRect();
    box.style.display = 'block'; box.style.left = r.left + 'px'; box.style.top = r.top + 'px';
    box.style.width = r.width + 'px'; box.style.height = r.height + 'px';
    tagBox.style.display = 'block'; tagBox.style.left = r.left + 'px';
    tagBox.style.top = Math.max(0, r.top - 20) + 'px';
    tagBox.textContent = (el.tagName || '').toLowerCase() + (el.id ? '#' + el.id : '') + (el.className && typeof el.className === 'string' ? '.' + el.className.split(/\s+/).filter(Boolean).slice(0, 2).join('.') : '');
  }
  window.addEventListener('mousemove', (e) => { if (!st.active) return; highlight(e.target); }, true);
  window.addEventListener('keydown', (e) => { if (st.active && e.key === 'Escape') { st.active = false; box.style.display = 'none'; tagBox.style.display = 'none'; st.result = { cancelled: true }; } }, true);
  window.addEventListener('click', (e) => {
    if (!st.active) return;
    e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation();
    const el = e.target; const r = el.getBoundingClientRect();
    st.active = false; box.style.display = 'none'; tagBox.style.display = 'none';
    let dpr = window.devicePixelRatio || 1;
    st.result = {
      kind: st.kind,
      topX: r.left + r.width / 2, topY: r.top + r.height / 2,
      localX: r.left + r.width / 2, localY: r.top + r.height / 2,
      width: r.width, height: r.height,
      tag: (el.tagName || '').toLowerCase(),
      selector: buildSelector(el),
      inIframe: window !== window.top,
      dpr: dpr,
      pageUrl: location.href,
      pickedAt: Date.now(),
      framePath: []
    };
  }, true);
  return true;
})()
"#;

fn start_pick_js(kind: PickKind) -> String {
    format!(
        "(() => {{ const st = window.__gePick; if (!st) return 'NO_PICKER'; st.kind = '{}'; st.result = null; st.active = true; return 'OK'; }})()",
        pick_kind_js(kind)
    )
}

fn cancel_pick_js() -> &'static str {
    "(() => { const st = window.__gePick; if (!st) return true; st.active = false; st.result = null; const b = document.getElementById('__ge_pick_box__'); if (b) b.style.display = 'none'; return true; })()"
}

fn poll_pick_js() -> &'static str {
    "(() => { const st = window.__gePick; if (!st || !st.result) return ''; return JSON.stringify(st.result); })()"
}

fn clear_pick_js() -> &'static str {
    "(() => { const st = window.__gePick; if (st) st.result = null; return true; })()"
}

fn selector_js(selector: &str, action: &str) -> String {
    let sel = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".into());
    match action {
        "focus" => format!("(() => {{ const el = document.querySelector({sel}); if (!el) return false; el.focus(); if (el.select) el.select(); return true; }})()"),
        "rect" => format!("(() => {{ const el = document.querySelector({sel}); if (!el) return null; const r = el.getBoundingClientRect(); return {{x: r.left + r.width/2, y: r.top + r.height/2, w: r.width, h: r.height}}; }})()"),
        _ => "null".into(),
    }
}

fn sync_snapshot_url(session: Option<&mut Session>, snapshot: &mut BrowserStateSnapshot) -> bool {
    let Some(s) = session else { return false };
    if matches!(s.child.try_wait(), Ok(Some(_))) {
        return false;
    }
    let Ok(cur) = s.client.page_url() else { return false };
    if cdp::is_blank_or_internal_url(&cur) || cur == snapshot.url {
        return false;
    }
    snapshot.url = cur;
    true
}

fn worker(rx: mpsc::Receiver<BrowserCommand>, tx: mpsc::Sender<BrowserEvent>, data_dir: PathBuf) {
    let mut session: Option<Session> = None;
    let mut snapshot = BrowserStateSnapshot::default();
    let mut pending_pick: Option<PickKind> = None;

    let emit_state = |tx: &mpsc::Sender<BrowserEvent>, snapshot: &BrowserStateSnapshot| {
        let _ = tx.send(BrowserEvent::State(snapshot.clone()));
    };

    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(800)) {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if pending_pick.is_none() && sync_snapshot_url(session.as_mut(), &mut snapshot) {
                    emit_state(&tx, &snapshot);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd {
            BrowserCommand::Open { url, kernel } => {
                // 先关闭旧会话
                if let Some(mut s) = session.take() {
                    let _ = s.client.call("Browser.close", json!({}));
                    let _ = s.child.kill();
                    let _ = s.child.wait();
                }
                snapshot = BrowserStateSnapshot { kernel, ..Default::default() };
                pending_pick = None;
                let exe = match cdp::find_browser(kernel) {
                    Some(e) => e,
                    None => {
                        let alt = match kernel {
                            BrowserKernel::Chrome => BrowserKernel::Edge,
                            BrowserKernel::Edge => BrowserKernel::Chrome,
                        };
                        let hint = if cdp::find_browser(alt).is_some() {
                            format!("未找到 {}（检测到本机已安装 {}，请切换内核后再打开）", kernel.label(), alt.label())
                        } else {
                            format!("未找到 {}（请先安装，或确认默认安装路径）", kernel.label())
                        };
                        let _ = tx.send(BrowserEvent::Opened {
                            ok: false,
                            error: Some(hint),
                            url: url.clone(),
                            kernel,
                        });
                        continue;
                    }
                };
                let port = match cdp::free_port() {
                    Some(p) => p,
                    None => {
                        let _ = tx.send(BrowserEvent::Opened { ok: false, error: Some("无法分配调试端口".into()), url: url.clone(), kernel });
                        continue;
                    }
                };
                let _ = tx.send(BrowserEvent::Log(format!("启动 {}（{}），调试端口 {port}", kernel.label(), exe.display())));
                let profile = data_dir.join("browser-profile").join(kernel.label().to_lowercase());
                let _ = std::fs::create_dir_all(&profile);
                let norm = cdp::normalize_url(&url);
                let child = match cdp::launch_browser(kernel, &norm, &profile, port) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Opened { ok: false, error: Some(e), url: url.clone(), kernel });
                        continue;
                    }
                };
                let ws = match cdp::wait_for_page_target(port, Duration::from_secs(20)) {
                    Ok(ws) => ws,
                    Err(e) => {
                        let mut child = child;
                        let _ = child.kill();
                        let _ = tx.send(BrowserEvent::Opened { ok: false, error: Some(e), url: url.clone(), kernel });
                        continue;
                    }
                };
                let mut client = match cdp::CdpClient::connect(&ws) {
                    Ok(c) => c,
                    Err(e) => {
                        let mut child = child;
                        let _ = child.kill();
                        let _ = tx.send(BrowserEvent::Opened { ok: false, error: Some(e), url: url.clone(), kernel });
                        continue;
                    }
                };
                let _ = client.call("Page.enable", json!({}));
                let _ = client.call("Runtime.enable", json!({}));
                let _ = client.call("Emulation.setFocusEmulationEnabled", json!({"enabled": true}));
                // 保存 origin → 拾取配置（跨会话复用）。
                // 若启动瞬间仍处于 about:blank / 内部页，保留调用方传入的真实网址，避免把输入框冲成 about:blank。
                let raw_url = client.page_url().unwrap_or_default();
                let actual_url = if cdp::is_blank_or_internal_url(&raw_url) && !cdp::is_blank_or_internal_url(&norm) {
                    norm.clone()
                } else if !raw_url.trim().is_empty() {
                    raw_url
                } else {
                    norm.clone()
                };
                snapshot.open = true;
                snapshot.url = actual_url.clone();
                snapshot.kernel = kernel;
                snapshot.picks.clear();
                snapshot.pending_pick = None;
                session = Some(Session { child, client });
                emit_state(&tx, &snapshot);
                let _ = tx.send(BrowserEvent::Opened { ok: true, error: None, url: actual_url, kernel });
            }
            BrowserCommand::Close => {
                if let Some(mut s) = session.take() {
                    let _ = s.client.call("Browser.close", json!({}));
                    std::thread::sleep(Duration::from_millis(150));
                    let _ = s.child.kill();
                    let _ = s.child.wait();
                }
                snapshot.open = false;
                snapshot.url.clear();
                snapshot.pending_pick = None;
                snapshot.fingerprint.clear();
                pending_pick = None;
                emit_state(&tx, &snapshot);
                let _ = tx.send(BrowserEvent::Closed);
            }
            BrowserCommand::Navigate(url) => {
                let norm = cdp::normalize_url(&url);
                let ok = match session.as_mut() {
                    Some(s) => match s.client.navigate(&norm) {
                        Ok(_) => {
                            snapshot.url = norm.clone();
                            emit_state(&tx, &snapshot);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    },
                    None => Err("浏览器尚未打开".to_string()),
                };
                let _ = tx.send(BrowserEvent::Navigated { ok: ok.is_ok(), url: norm, error: ok.err() });
            }
            BrowserCommand::StartPick(kind) => {
                let ok = match session.as_mut() {
                    Some(s) => {
                        let _ = s.client.evaluate(PICKER_INSTALL_JS, false);
                        match s.client.evaluate(&start_pick_js(kind), false) {
                            Ok(Value::String(v)) if v == "OK" => Ok(()),
                            Ok(_) => Err("拾取脚本未能注入页面".to_string()),
                            Err(e) => Err(e),
                        }
                    }
                    None => Err("浏览器尚未打开".to_string()),
                };
                match ok {
                    Ok(_) => {
                        pending_pick = Some(kind);
                        snapshot.pending_pick = Some(kind);
                        emit_state(&tx, &snapshot);
                        let _ = tx.send(BrowserEvent::Log(format!("请到浏览器窗口里点击{}；按 Esc 取消", kind.label())));
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Log(format!("开始拾取失败：{e}")));
                    }
                }
            }
            BrowserCommand::CancelPick => {
                if let Some(s) = session.as_mut() {
                    let _ = s.client.evaluate(cancel_pick_js(), false);
                }
                pending_pick = None;
                snapshot.pending_pick = None;
                emit_state(&tx, &snapshot);
                let _ = tx.send(BrowserEvent::Log("已取消拾取".into()));
            }
            BrowserCommand::PollPick => {
                let Some(kind) = pending_pick else { continue };
                let Some(s) = session.as_mut() else { continue };
                let raw = s.client.evaluate(poll_pick_js(), false);
                let text = match raw {
                    Ok(Value::String(v)) if !v.is_empty() => v,
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                let _ = s.client.evaluate(clear_pick_js(), false);
                if v.get("cancelled").and_then(|x| x.as_bool()).unwrap_or(false) {
                    pending_pick = None;
                    snapshot.pending_pick = None;
                    emit_state(&tx, &snapshot);
                    let _ = tx.send(BrowserEvent::Log("拾取被 Esc 取消".into()));
                    continue;
                }
                let selector = v.get("selector").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let pick = PickResult {
                    kind,
                    mode: PickMode::Element,
                    top_x: v.get("topX").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    top_y: v.get("topY").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    local_x: v.get("localX").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    local_y: v.get("localY").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    frame_path: vec![],
                    selector: if selector.is_empty() { None } else { Some(selector) },
                    candidates: None,
                    width: v.get("width").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    height: v.get("height").and_then(|x| x.as_f64()).unwrap_or(0.0),
                    tag: v.get("tag").and_then(|x| x.as_str()).map(|s| s.to_string()),
                    in_iframe: v.get("inIframe").and_then(|x| x.as_bool()).unwrap_or(false),
                    picked_at: v.get("pickedAt").and_then(|x| x.as_i64()).unwrap_or_else(now_ms),
                };
                pending_pick = None;
                snapshot.pending_pick = None;
                snapshot.picks.insert(kind, pick.clone());
                let _ = sync_snapshot_url(session.as_mut(), &mut snapshot);
                emit_state(&tx, &snapshot);
                let _ = tx.send(BrowserEvent::Pick(pick));
            }
            BrowserCommand::Coordinate { kind, x, y, w, h } => {
                let pick = PickResult {
                    kind,
                    mode: PickMode::Coordinate,
                    top_x: x,
                    top_y: y,
                    local_x: x,
                    local_y: y,
                    width: w.max(0.0),
                    height: h.max(0.0),
                    picked_at: now_ms(),
                    ..Default::default()
                };
                snapshot.picks.insert(kind, pick.clone());
                emit_state(&tx, &snapshot);
                let _ = tx.send(BrowserEvent::Pick(pick));
            }
            BrowserCommand::ViewportShot => {
                let Some(s) = session.as_mut() else {
                    let _ = tx.send(BrowserEvent::ViewportShot { ok: false, base64: None, vw: 0.0, vh: 0.0, error: Some("浏览器尚未打开".into()) });
                    continue;
                };
                // 视口尺寸以 CSS 像素计；截图是设备像素，两者之比就是 devicePixelRatio。
                let metrics = s.client.call("Page.getLayoutMetrics", json!({})).ok();
                let (vw, vh) = metrics
                    .as_ref()
                    .and_then(|m| m.get("cssVisualViewport"))
                    .and_then(|v| Some((v.get("clientWidth")?.as_f64()?, v.get("clientHeight")?.as_f64()?)))
                    .unwrap_or((0.0, 0.0));
                let shot = s.client.call("Page.captureScreenshot", json!({"format": "png"}));
                match shot {
                    Ok(v) => {
                        let b64 = v.get("data").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let ok = !b64.is_empty() && vw > 0.0 && vh > 0.0;
                        let _ = tx.send(BrowserEvent::ViewportShot { ok, base64: Some(b64), vw, vh, error: if ok { None } else { Some("截取页面失败或视口尺寸无效".into()) } });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::ViewportShot { ok: false, base64: None, vw, vh, error: Some(e) });
                    }
                }
            }
            BrowserCommand::SetPicks { picks } => {
                // 只补上当前没有的项，避免覆盖用户本次会话里新拾取的结果。
                for (kind, pick) in picks {
                    snapshot.picks.entry(kind).or_insert(pick);
                }
                let _ = tx.send(BrowserEvent::State(snapshot.clone()));
            }
            BrowserCommand::Screenshot { clip } => {
                let Some(s) = session.as_mut() else {
                    let _ = tx.send(BrowserEvent::Screenshot { ok: false, base64: None, error: Some("浏览器尚未打开".into()) });
                    continue;
                };
                let mut params = json!({"format": "png"});
                if let Some((x, y, w, h)) = clip {
                    if w > 1.0 && h > 1.0 {
                        params["clip"] = json!({"x": x, "y": y, "width": w, "height": h, "scale": 1});
                        params["captureBeyondViewport"] = json!(true);
                    }
                }
                match s.client.call("Page.captureScreenshot", params) {
                    Ok(v) => {
                        let b64 = v.get("data").and_then(|x| x.as_str()).unwrap_or("").to_string();
                        let _ = tx.send(BrowserEvent::Screenshot { ok: !b64.is_empty(), base64: Some(b64), error: None });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Screenshot { ok: false, base64: None, error: Some(e) });
                    }
                }
            }
            BrowserCommand::Eval { expr } => {
                let Some(s) = session.as_mut() else {
                    let _ = tx.send(BrowserEvent::Eval { value: None, error: Some("浏览器尚未打开".into()) });
                    continue;
                };
                match s.client.evaluate(&expr, true) {
                    Ok(v) => {
                        let _ = tx.send(BrowserEvent::Eval { value: Some(v), error: None });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Eval { value: None, error: Some(e) });
                    }
                }
            }
            BrowserCommand::FocusSelector(sel) => {
                let res = match session.as_mut() {
                    Some(s) => s.client.evaluate(&selector_js(&sel, "focus"), false),
                    None => Err("浏览器尚未打开".into()),
                };
                let _ = tx.send(BrowserEvent::Eval { value: res.as_ref().ok().cloned(), error: res.err() });
            }
            BrowserCommand::InsertText(text) => {
                let res = match session.as_mut() {
                    Some(s) => s.client.insert_text(&text),
                    None => Err("浏览器尚未打开".into()),
                };
                let _ = tx.send(BrowserEvent::Eval { value: None, error: res.err() });
            }
            BrowserCommand::FillScore { selector, text } => {
                let res: Result<Option<String>, String> = (|| {
                    let s = session.as_mut().ok_or("浏览器尚未打开")?;
                    let focused = s.client.evaluate(&selector_js(&selector, "focus"), false)?;
                    if focused != Value::Bool(true) {
                        return Err("找不到分数输入框，请重新拾取".into());
                    }
                    // 对齐 Electron auto-runner：必须 Ctrl+A + Backspace 清空旧值，
                    // 防止 input[type="number"] 上 el.select() 失效导致旧值拼接（如 08/88）。
                    s.client.select_all_and_clear()?;
                    s.client.insert_text(&text)?;
                    let sel = serde_json::to_string(&selector).unwrap_or_else(|_| "\"\"".into());
                    let read = s.client.evaluate(
                        &format!("(() => {{ const el = document.querySelector({sel}); return el ? String(el.value) : null; }})()"),
                        false,
                    )?;
                    Ok(read.as_str().map(|x| x.to_string()))
                })();
                match res {
                    Ok(v) => {
                        let _ = tx.send(BrowserEvent::Eval { value: v.map(Value::String), error: None });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Eval { value: None, error: Some(e) });
                    }
                }
            }
            BrowserCommand::ClickSelector(sel) => {
                let res: Result<(), String> = (|| {
                    let s = session.as_mut().ok_or("浏览器尚未打开")?;
                    let rect = s.client.evaluate(&selector_js(&sel, "rect"), false)?;
                    let (x, y) = match rect {
                        Value::Null => return Err(format!("找不到元素：{sel}")),
                        v => (
                            v.get("x").and_then(|v| v.as_f64()).unwrap_or(-1.0),
                            v.get("y").and_then(|v| v.as_f64()).unwrap_or(-1.0),
                        ),
                    };
                    if x < 0.0 || y < 0.0 {
                        return Err("元素不可见（坐标为负）".into());
                    }
                    s.client.click(x, y)
                })();
                let _ = tx.send(BrowserEvent::Eval { value: None, error: res.err() });
            }
            BrowserCommand::ClickAt { x, y } => {
                let res = match session.as_mut() {
                    Some(s) => check_button(&mut s.client, x, y).and_then(|_| s.client.click(x, y)),
                    None => Err("浏览器尚未打开".to_string()),
                };
                let _ = tx.send(BrowserEvent::Eval { value: None, error: res.err() });
            }
            BrowserCommand::FillScoreAt { x, y, text } => {
                let res: Result<Option<String>, String> = (|| {
                    let s = session.as_mut().ok_or("浏览器尚未打开")?;
                    let probe = point_input(&mut s.client, x, y, "focus")?;
                    if probe["focused"] != true {
                        return Err("分数框未获得焦点，已停止填分".into());
                    }
                    s.client.select_all_and_clear()?;
                    s.client.insert_text(&text)?;
                    let read = point_input(&mut s.client, x, y, "read")?["value"].clone();
                    Ok(read.as_str().map(|x| x.to_string()))
                })();
                match res {
                    Ok(v) => {
                        let _ = tx.send(BrowserEvent::Eval { value: v.map(Value::String), error: None });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Eval { value: None, error: Some(e) });
                    }
                }
            }
            BrowserCommand::PressKey(key) => {
                let res = match session.as_mut() {
                    Some(s) => s.client.press_key(&key),
                    None => Err("浏览器尚未打开".into()),
                };
                let _ = tx.send(BrowserEvent::Eval { value: None, error: res.err() });
            }
            BrowserCommand::ProbePoint { selector, x, y, submit_selector, submit_x, submit_y } => {
                let js = probe_point_js(selector.as_deref(), x, y, submit_selector.as_deref(), submit_x, submit_y);
                let res = match session.as_mut() {
                    Some(s) if selector.is_none() => point_input(&mut s.client, x, y, "probe"),
                    Some(s) => s.client.evaluate(&js, false),
                    None => Err("浏览器尚未打开".into()),
                };
                match res {
                    Ok(v) => {
                        let tag = v.get("tag").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(|t| t.to_string());
                        let id = v.get("id").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(|t| t.to_string());
                        let is_submit = v.get("isSubmit").and_then(|t| t.as_bool()).unwrap_or(false);
                        let _ = tx.send(BrowserEvent::Probe { ok: true, hit_tag: tag, hit_id: id, hit_is_submit: is_submit, error: None });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Probe { ok: false, hit_tag: None, hit_id: None, hit_is_submit: false, error: Some(e) });
                    }
                }
            }
            BrowserCommand::BlurReadback { selector, x, y } => {
                let js = blur_readback_js(selector.as_deref(), x, y);
                let res = match session.as_mut() {
                    Some(s) if selector.is_none() => point_input(&mut s.client, x, y, "blur"),
                    Some(s) => s.client.evaluate(&js, false),
                    None => Err("浏览器尚未打开".into()),
                };
                match res {
                    Ok(v) => {
                        let found = v.get("found").and_then(|t| t.as_bool()).unwrap_or(false);
                        let value = if found { v.get("value").and_then(|t| t.as_str()).map(|s| s.to_string()) } else { None };
                        let _ = tx.send(BrowserEvent::Readback { value, found });
                    }
                    Err(_) => {
                        let _ = tx.send(BrowserEvent::Readback { value: None, found: false });
                    }
                }
            }
            BrowserCommand::ButtonState { selector, x, y } => {
                let js = button_state_js(selector.as_deref(), x, y);
                let res = match session.as_mut() {
                    Some(s) if selector.is_none() => point_button(&mut s.client, x, y),
                    Some(s) => s.client.evaluate(&js, false),
                    None => Err("浏览器尚未打开".into()),
                };
                match res {
                    Ok(v) => {
                        let found = v.get("found").and_then(|t| t.as_bool()).unwrap_or(false);
                        let disabled = v.get("disabled").and_then(|t| t.as_bool()).unwrap_or(true);
                        let _ = tx.send(BrowserEvent::ButtonState { found, disabled });
                    }
                    Err(_) => {
                        let _ = tx.send(BrowserEvent::ButtonState { found: false, disabled: true });
                    }
                }
            }
            BrowserCommand::Fingerprint { selectors_json } => {
                let js = crate::core::selector::structure_fingerprint_script(&selectors_json);
                let res = match session.as_mut() {
                    Some(s) => s.client.evaluate(&js, false),
                    None => Err("浏览器尚未打开".into()),
                };
                match res {
                    Ok(Value::String(v)) => {
                        let _ = tx.send(BrowserEvent::Fingerprint { value: Some(v), error: None });
                    }
                    Ok(v) => {
                        let _ = tx.send(BrowserEvent::Fingerprint { value: Some(v.to_string()), error: None });
                    }
                    Err(e) => {
                        let _ = tx.send(BrowserEvent::Fingerprint { value: None, error: Some(e) });
                    }
                }
            }
        }
        let _ = tx.send(BrowserEvent::State(snapshot.clone()));
    }
    if let Some(mut s) = session.take() {
        let _ = s.client.call("Browser.close", json!({}));
        let _ = s.child.wait();
    }
}

/// URL 归一化为 profile key（origin + pathname，去掉 query/hash）。
/// 与 Electron 版 `profileKeyForUrl` 的意图一致。

/// 提交闸门「点击前预检」的页面脚本：做 elementFromPoint，回报命中的标签、id，以及是否命中提交按钮。
/// 有选择器时按选择器取元素并回溯到可交互的祖先；否则按坐标取点。提交按钮由选择器或坐标描述。
pub fn probe_point_js(selector: Option<&str>, x: f64, y: f64, submit_selector: Option<&str>, submit_x: f64, submit_y: f64) -> String {
    let sel = selector.map(js_string).unwrap_or_else(|| "null".into());
    let sub = submit_selector.map(js_string).unwrap_or_else(|| "null".into());
    format!(
        "(() => {{
            let el = null;
            if ({sel} !== null) {{ try {{ el = document.querySelector({sel}); }} catch (e) {{ el = null; }} }}
            else {{ el = document.elementFromPoint({x}, {y}); }}
            if (el && el.closest) {{ const a = el.closest('input,textarea,button,a,[role=\"button\"],input[type=\"submit\"],input[type=\"button\"],input[type=\"checkbox\"],input[type=\"radio\"]'); if (a) el = a; }}
            if (!el) return {{ tag: null, id: null, isSubmit: false }};
            let sub = null;
            if ({sub} !== null) {{ try {{ sub = document.querySelector({sub}); }} catch (e) {{ sub = null; }} }}
            else if ({submit_x} >= 0) {{ sub = document.elementFromPoint({submit_x}, {submit_y}); if (sub && sub.closest) sub = sub.closest('button,a,[role=\"button\"],input[type=\"submit\"],input[type=\"button\"]') || sub; }}
            const isSubmit = !!sub && (el === sub || sub.contains(el) || el.contains(sub));
            return {{ tag: (el.tagName || '').toLowerCase(), id: el.id || null, isSubmit: isSubmit }};
        }})()"
    )
}

/// 提交闸门「失焦后回读」的页面脚本：找到输入框，失焦让它结算，再读它的值。
pub fn blur_readback_js(selector: Option<&str>, x: f64, y: f64) -> String {
    let sel = selector.map(js_string).unwrap_or_else(|| "null".into());
    format!(
        "(() => {{
            let el = null;
            if ({sel} !== null) {{ try {{ el = document.querySelector({sel}); }} catch (e) {{ el = null; }} }}
            else {{
                const hit = document.elementFromPoint({x}, {y});
                el = hit && hit.closest ? hit.closest('input,textarea,[contenteditable=\"true\"]') : null;
                if (!el) el = hit;
            }}
            if (!el) return {{ found: false, value: null }};
            try {{ el.focus(); el.blur(); }} catch (e) {{}}
            const value = ('value' in el) ? String(el.value) : String(el.textContent || '');
            return {{ found: true, value: value }};
        }})()"
    )
}

/// 提交闸门「提交按钮状态」的页面脚本：是否启用（disabled / aria-disabled / class 含 disabled）。
pub fn button_state_js(selector: Option<&str>, x: f64, y: f64) -> String {
    let sel = selector.map(js_string).unwrap_or_else(|| "null".into());
    format!(
        "(() => {{
            let el = null;
            if ({sel} !== null) {{ try {{ el = document.querySelector({sel}); }} catch (e) {{ el = null; }} }}
            else {{
                const hit = document.elementFromPoint({x}, {y});
                el = hit && hit.closest ? hit.closest('button,a,[role=\"button\"],input[type=\"submit\"],input[type=\"button\"]') : hit;
            }}
            if (!el) return {{ found: false, disabled: true }};
            const disabled = !!el.disabled || el.getAttribute('aria-disabled') === 'true' || el.classList.contains('disabled');
            return {{ found: true, disabled: disabled }};
        }})()"
    )
}

/// 把任意字符串转成可以嵌进 JS 字面量的 JSON 字符串（带引号，转义引号与反斜杠等）。
fn js_string(s: &str) -> String {
    serde_json::Value::String(s.to_string()).to_string()
}

pub fn pick_profile_key(raw_url: &str) -> String {
    match url::Url::parse(&cdp::normalize_url(raw_url)) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("").to_lowercase();
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{}://{}{}{}", u.scheme(), host, port, u.path().trim_end_matches('/'))
        }
        Err(_) => raw_url.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_script_contains_global() {
        assert!(PICKER_INSTALL_JS.contains("window.__gePick"));
        assert!(PICKER_INSTALL_JS.contains("buildSelector"));
    }

    #[test]
    fn selector_js_escapes_quotes() {
        let js = selector_js("input[name=\"score\"]", "focus");
        assert!(js.contains("input[name=\\\"score\\\"]"));
    }

    #[test]
    fn profile_key_drops_query_and_hash() {
        assert_eq!(pick_profile_key("https://www.7net.cc/a/b/?x=1#h"), "https://www.7net.cc/a/b");
        assert_eq!(pick_profile_key("mark.7net.cc"), "https://mark.7net.cc");
    }
}

// 使用浏览器的命中测试取得实际节点。在子文档所属上下文执行回读；无法解析时拒绝操作。
fn on_point(client: &mut cdp::CdpClient, x: f64, y: f64, body: &str) -> Result<Value, String> {
    if !x.is_finite() || !y.is_finite() || x < 0. || y < 0. {
        return Err("无效的页面坐标".into());
    }
    let hit = client.call("DOM.getNodeForLocation", json!({"x":x.floor() as i32,"y":y.floor() as i32}))?;
    let id = hit["backendNodeId"].as_i64().ok_or("未命中页面元素")?;
    let obj = client.call("DOM.resolveNode", json!({"backendNodeId":id}))?;
    let object = obj["object"]["objectId"].as_str().ok_or("无法定位页面元素")?;
    let response = client.call("Runtime.callFunctionOn", json!({"objectId":object,"functionDeclaration":body,"returnByValue":true}));
    let _ = client.call("Runtime.releaseObject", json!({"objectId":object}));
    response?["result"].get("value").cloned().ok_or_else(|| "无法核对页面元素".into())
}

fn point_input(client: &mut cdp::CdpClient, x: f64, y: f64, action: &str) -> Result<Value, String> {
    on_point(
        client,
        x,
        y,
        &format!(
            r#"function(){{
        const el=this.closest('input,textarea');
        if (!el || el.disabled || el.readOnly || !['text','number','tel','search','textarea'].includes(el.type))
            return {{found:false,isSubmit:!!this.closest('button,input[type=submit],[role=button]')}};
        if ('{action}'==='focus') el.focus();
        if ('{action}'==='blur') el.blur();
        if(!el.isConnected) return {{found:false}};
        return {{found:true,tag:el.tagName.toLowerCase(),id:el.id,focused:el.ownerDocument.activeElement===el,value:String(el.value)}};
    }}"#
        ),
    )
}

fn point_button(client: &mut cdp::CdpClient, x: f64, y: f64) -> Result<Value, String> {
    on_point(
        client,
        x,
        y,
        r#"function(){
        const el=this.closest('button,a,[role=button],input[type=submit],input[type=button]');
        return {found:!!el,disabled:!el || el.matches(':disabled,[aria-disabled=true],.disabled')};
    }"#,
    )
}
fn check_button(client: &mut cdp::CdpClient, x: f64, y: f64) -> Result<(), String> {
    let button = point_button(client, x, y)?;
    if button["found"] == true && button["disabled"] == false {
        Ok(())
    } else {
        Err("提交按钮不可用".into())
    }
}
