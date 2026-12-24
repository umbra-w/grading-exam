//! 原生 CDP 客户端：驱动系统 Chrome / Edge（`--remote-debugging-port`），不依赖 Electron / WebView。
//!
//! 线程模型：本模块全是同步阻塞接口，`CdpClient` 不要求 `Sync`。
//! 约定由后台线程独占持有，UI 线程通过 channel 发命令，避免在 egui 主线程上卡住。
//!
//! ⚠ 验证状态：查找浏览器 / 启动 / 等待 target / WebSocket 调用只做了编译检查与纯函数单测，
//! **没有在真实阅卷平台上验证过**（本机没有平台账号）。首次上真机时至少要复核：
//! `Input.dispatchMouseEvent` 的坐标语义、`Input.insertText` 对受控组件的效果，
//! 以及 Chrome / Edge 在新版本下对 `--remote-debugging-port` 的策略变化。

use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::WebSocket;
use url::Url;

use crate::model::BrowserKernel;

/// 单次 CDP 调用等待响应的默认超时（读写共用）。
const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// 探测 `/json/list` 时单次 TCP 连接与读写的超时。本机端口，正常情况下毫秒级返回。
const HTTP_PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// 轮询 `/json/list` 的间隔。
const TARGET_POLL_INTERVAL: Duration = Duration::from_millis(120);
/// `/json/list` 响应体上限，防止异常对端把内存吃光。
const MAX_HTTP_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/* ============================================================ 浏览器定位与启动 */

fn browser_exe_name(kernel: BrowserKernel) -> &'static str {
    match kernel {
        BrowserKernel::Chrome => "chrome.exe",
        BrowserKernel::Edge => "msedge.exe",
    }
}

/// 安装目录下 exe 的相对路径（逐段 join，避免手写分隔符在非 Windows 上不可测）。
fn browser_install_subpath(kernel: BrowserKernel) -> PathBuf {
    let mut p = PathBuf::new();
    match kernel {
        BrowserKernel::Chrome => {
            p.push("Google");
            p.push("Chrome");
            p.push("Application");
        }
        BrowserKernel::Edge => {
            p.push("Microsoft");
            p.push("Edge");
            p.push("Application");
        }
    }
    p.push(browser_exe_name(kernel));
    p
}

/// 常见的浏览器安装根目录环境变量。用 `var_os` 逐个容错：任何一个不存在都不影响其余候选。
const BROWSER_BASE_ENV_VARS: [&str; 4] = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "LOCALAPPDATA"];

/// 纯函数：按“常见安装目录 → PATH”的顺序生成候选可执行文件路径。
/// 单独抽出来是为了能用假的环境变量做单测，不依赖本机实际装了什么。
fn collect_browser_candidates(
    kernel: BrowserKernel,
    env: &dyn Fn(&str) -> Option<OsString>,
    path_var: Option<OsString>,
) -> Vec<PathBuf> {
    let exe = browser_exe_name(kernel);
    let rel = browser_install_subpath(kernel);
    let mut out = Vec::new();
    for var in BROWSER_BASE_ENV_VARS {
        if let Some(base) = env(var) {
            if !base.is_empty() {
                out.push(PathBuf::from(base).join(&rel));
            }
        }
    }
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            out.push(dir.join(exe));
        }
    }
    out
}

#[cfg(windows)]
fn parse_app_path_value(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

#[cfg(windows)]
fn reg_get_app_path(hive: isize, sub_key: &str) -> Option<PathBuf> {
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    const RRF_RT_REG_EXPAND_SZ: u32 = 0x0000_0004;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            lp_sub_key: *const u16,
            lp_value: *const u16,
            dw_flags: u32,
            pdw_type: *mut u32,
            pv_data: *mut u8,
            pcb_data: *mut u32,
        ) -> i32;
    }
    let sub: Vec<u16> = sub_key.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let mut size: u32 = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            hive,
            sub.as_ptr(),
            std::ptr::null(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let len = (size as usize / std::mem::size_of::<u16>()).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]);
    let text = text.trim_end_matches('\0');
    parse_app_path_value(text)
}

#[cfg(windows)]
fn find_browser_in_registry(exe: &str) -> Option<PathBuf> {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as isize;
    let keys = [
        (HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}")),
        (HKEY_CURRENT_USER, format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}")),
        (HKEY_LOCAL_MACHINE, format!(r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths\{exe}")),
    ];
    keys.into_iter()
        .filter_map(|(hive, key)| reg_get_app_path(hive, &key))
        .find(|p| p.is_file())
}

/// 在 Windows 常见安装目录（ProgramFiles、ProgramFiles(x86)、ProgramW6432、LOCALAPPDATA）、
/// PATH 以及注册表 `App Paths` 中查找 `chrome.exe` / `msedge.exe`。找不到返回 `None`。
///
/// 只认系统安装的 Chrome / Edge，不会回退到 Electron 或 WebView2。
pub fn find_browser(kernel: BrowserKernel) -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name);
    let candidates = collect_browser_candidates(kernel, &env, std::env::var_os("PATH"));
    if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }
    #[cfg(windows)]
    {
        return find_browser_in_registry(browser_exe_name(kernel));
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 检测启动时的默认浏览器内核：优先 Chrome；未装 Chrome 但装了 Edge 时自动选 Edge。
pub fn detect_default_kernel() -> BrowserKernel {
    if find_browser(BrowserKernel::Chrome).is_some() {
        BrowserKernel::Chrome
    } else if find_browser(BrowserKernel::Edge).is_some() {
        BrowserKernel::Edge
    } else {
        BrowserKernel::Chrome
    }
}

/// 绑定 `127.0.0.1:0` 让系统分配一个空闲端口，随即释放，返回端口号。
///
/// 释放到浏览器真正监听之间存在竞态窗口；调用方启动浏览器后仍应以
/// [`wait_for_page_target`] 能否连上为准，不应假定端口必然可用。
pub fn free_port() -> Option<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    listener.local_addr().ok().map(|addr| addr.port())
}

/// 纯函数：构造浏览器启动参数。放在单独函数里方便单测。
fn browser_args(url: &str, profile_dir: &Path, port: u16) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    args.push(OsString::from(format!("--remote-debugging-port={port}")));

    // 目录与值拼成一个参数，目录里含空格或 `=` 时不会被拆开。
    let mut user_data_dir = OsString::from("--user-data-dir=");
    user_data_dir.push(profile_dir.as_os_str());
    args.push(user_data_dir);

    args.push(OsString::from("--no-first-run"));
    args.push(OsString::from("--no-default-browser-check"));
    // 新版 Chrome 会校验 WebSocket 的 Origin；客户端即便不带 Origin，显式放开也更稳。
    args.push(OsString::from("--remote-allow-origins=*"));
    args.push(OsString::from("--new-window"));
    if !url.trim().is_empty() {
        args.push(OsString::from(url));
    }
    args
}

/// 启动一个使用独立 `profile_dir` 的浏览器进程并返回子进程句柄。
///
/// 独立 user-data-dir 既是为了不碰用户正在用的浏览器配置，也是 Chrome 136+ 仍允许
/// `--remote-debugging-port` 的前提（默认配置目录会被拒绝开启远程调试）。
/// 子进程的 stdin/stdout/stderr 均接到 null：浏览器是 GUI 程序，管道不消费会把它堵住。
pub fn launch_browser(
    kernel: BrowserKernel,
    url: &str,
    profile_dir: &Path,
    port: u16,
) -> Result<Child, String> {
    let exe = find_browser(kernel).ok_or_else(|| {
        format!(
            "未找到 {} 浏览器可执行文件（{}），请先安装，或确认其在常见安装目录 / PATH 中",
            kernel.label(),
            browser_exe_name(kernel)
        )
    })?;
    std::fs::create_dir_all(profile_dir)
        .map_err(|e| format!("创建浏览器独立配置目录失败（{}）：{e}", profile_dir.display()))?;

    // 相对路径先转成绝对路径再交给浏览器，避免浏览器进程的工作目录与调用方不一致。
    let profile_abs = if profile_dir.is_absolute() {
        profile_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("获取当前工作目录失败：{e}"))?
            .join(profile_dir)
    };
    let mut args = browser_args(url, &profile_abs, port);
    // 仅用于自动化测试：设置该环境变量后以无头模式启动，避免弹出窗口。
    if std::env::var("STARPAPER_BROWSER_HEADLESS").map(|v| v == "1").unwrap_or(false) {
        args.push(OsString::from("--headless=new"));
        args.push(OsString::from("--disable-gpu"));
    }

    Command::new(&exe)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 {} 浏览器失败（{}）：{e}", kernel.label(), exe.display()))
}

/* ============================================================ 调试端口 HTTP 探测 */

/// 解析 HTTP/1.x 响应：状态码 + 响应体。支持 Content-Length 与 chunked。
fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "浏览器调试端口返回的 HTTP 响应不完整（缺少头部结束标记）".to_string())?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|e| format!("浏览器调试端口返回的 HTTP 头部不是合法 UTF-8：{e}"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("无法解析浏览器调试端口的 HTTP 状态行：{status_line:?}"))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name == "content-length" {
            content_length = value.parse::<usize>().ok();
        } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        }
    }

    let body_raw = &raw[header_end + 4..];
    let body = if chunked {
        decode_chunked_body(body_raw)?
    } else if let Some(len) = content_length {
        if body_raw.len() < len {
            return Err(format!(
                "浏览器调试端口的 HTTP 响应体被截断（期望 {len} 字节，实际 {} 字节）",
                body_raw.len()
            ));
        }
        body_raw[..len].to_vec()
    } else {
        // 没有长度信息时只能读到连接关闭；HTTP/1.1 + Connection: close 下就是全部内容。
        body_raw.to_vec()
    };
    Ok((status, body))
}

/// 解码 `Transfer-Encoding: chunked` 的响应体。DevTools 的 `/json/list` 通常带 Content-Length，
/// 这里兼容分块只是防御——不同 Chromium 版本 / 代理层可能改变传输方式。
fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "浏览器调试端口的分块 HTTP 响应不完整（缺少块长度行）".to_string())?;
        let size_line = std::str::from_utf8(&data[..line_end])
            .map_err(|e| format!("浏览器调试端口的分块长度不是合法 UTF-8：{e}"))?;
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|e| format!("浏览器调试端口的分块长度无效（{size_text:?}）：{e}"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size + 2 {
            return Err("浏览器调试端口的分块 HTTP 响应体被截断".to_string());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    Ok(out)
}

/// 直连 `127.0.0.1:<port>` 的 `/json/list`，返回 target 数组。
///
/// 刻意手写 TcpStream 而不是用 reqwest：既能绕开系统 / 环境变量里的 HTTP 代理
/// （调试端口只监听本机，走代理必然失败），又不用为 reqwest 打开 blocking feature。
fn http_get_json_list(port: u16, io_timeout: Duration) -> Result<Vec<Value>, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, io_timeout)
        .map_err(|e| format!("连接浏览器调试端口 127.0.0.1:{port} 失败：{e}"))?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_nodelay(true);

    let request = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("向浏览器调试端口 127.0.0.1:{port} 发送请求失败：{e}"))?;
    let _ = stream.flush();

    let raw = read_http_response(&mut stream, MAX_HTTP_RESPONSE_BYTES)
        .map_err(|e| format!("读取浏览器调试端口 127.0.0.1:{port} 的响应失败：{e}"))?;
    let (status, body) = parse_http_response(&raw)?;
    if status != 200 {
        return Err(format!("浏览器调试端口 127.0.0.1:{port} 返回 HTTP {status}"));
    }
    serde_json::from_slice::<Vec<Value>>(&body)
        .map_err(|e| format!("解析浏览器调试目标列表失败：{e}"))
}

/// 读取一个完整的 HTTP 响应。
///
/// 不能 `read_to_end` 等对端关闭：Chrome / Edge 的调试端口在响应后保持连接（keep-alive），
/// 等.EOF 会一直等到读超时。做法是先读到头部结束，再按 `Content-Length` 把响应体读够；
/// 分块编码读到结束分块为止；两者都没有时才退回读到连接关闭（超时视为结束）。
fn read_http_response(stream: &mut TcpStream, limit: u64) -> std::io::Result<Vec<u8>> {
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "响应体超过大小上限");
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];

    let header_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(raw);
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() as u64 > limit {
            return Err(too_large());
        }
    };

    let head = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
    let content_length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok());
    let chunked = head
        .lines()
        .any(|line| line.starts_with("transfer-encoding:") && line.contains("chunked"));
    let body = header_end;

    let mut read_more = |raw: &mut Vec<u8>| -> std::io::Result<bool> {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(false);
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() as u64 > limit {
            return Err(too_large());
        }
        Ok(true)
    };

    if let Some(len) = content_length {
        while raw.len() < body + len {
            if !read_more(&mut raw)? {
                break;
            }
        }
    } else if chunked {
        // 结束分块是单独一行的 0，后面跟空行。
        while !raw[body..].windows(5).any(|w| w == b"0\r\n\r\n") {
            if !read_more(&mut raw)? {
                break;
            }
        }
    } else {
        while read_more(&mut raw)? {}
    }
    Ok(raw)
}

/// 读取 `http://127.0.0.1:<port>/json/list` 的 target 列表（不经系统代理）。
pub fn list_targets(port: u16) -> Result<Vec<Value>, String> {
    http_get_json_list(port, Duration::from_secs(2))
}

/// 判断 URL 是否是空白页或浏览器内部页（不适合作为平台真实地址覆盖输入框）。
pub fn is_blank_or_internal_url(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.is_empty()
        || u.starts_with("about:")
        || u.starts_with("devtools://")
        || u.starts_with("chrome://")
        || u.starts_with("edge://")
        || u.starts_with("chrome-extension://")
        || u.starts_with("edge-extension://")
}

/// 纯函数：从 `/json/list` 的 target 数组里挑选一个 `type == "page"` 的 target 的
/// `webSocketDebuggerUrl`。
///
/// `allow_fallback` 为 `false` 时只选外部真实页（排除 `about:blank`、`chrome://`、`edge://`、
/// `devtools://` 等）；为 `true` 时若无外部页则退回空白/内部页。
fn pick_page_ws_url_with_mode(targets: &[Value], allow_fallback: bool) -> Option<String> {
    let mut fallback: Option<String> = None;
    for target in targets {
        if target.get("type").and_then(Value::as_str) != Some("page") {
            continue;
        }
        let Some(ws_url) = target
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let page_url = target.get("url").and_then(Value::as_str).unwrap_or("");
        if !is_blank_or_internal_url(page_url) {
            return Some(ws_url.to_string());
        }
        if fallback.is_none() {
            fallback = Some(ws_url.to_string());
        }
    }
    if allow_fallback { fallback } else { None }
}

/// 纯函数：从 `/json/list` 中优先挑外部真实页，只有空白/内部页时退而求其次。
#[cfg(test)]
fn pick_page_ws_url(targets: &[Value]) -> Option<String> {
    pick_page_ws_url_with_mode(targets, true)
}

/// 轮询 `http://127.0.0.1:<port>/json/list`，直到出现 `type == "page"` 的 target，
/// 返回它的 `webSocketDebuggerUrl`；超时返回中文错误（带端口与最后一次探测失败原因）。
///
/// 前 2.5 秒（或超时一半）内优先等待非 `about:blank`/非内部页，防止 Edge/Chrome
/// `--new-window <url>` 首帧仍处于 `about:blank` 时就抢连导致地址栏变成空白页。
pub fn wait_for_page_target(port: u16, timeout: Duration) -> Result<String, String> {
    let started = Instant::now();
    let deadline = started + timeout;
    let fallback_after = Duration::from_millis(2500).min(timeout / 2);
    loop {
        let allow_fallback = started.elapsed() >= fallback_after;
        let last_error = match http_get_json_list(port, HTTP_PROBE_TIMEOUT) {
            Ok(targets) => {
                if let Some(ws_url) = pick_page_ws_url_with_mode(&targets, allow_fallback) {
                    return Ok(ws_url);
                }
                format!(
                    "调试端口已响应，但暂时没有合适的 page target（共 {} 个 target）",
                    targets.len()
                )
            }
            Err(e) => e,
        };
        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "等待浏览器页面调试目标超时（已等待 {} 毫秒，端口 {port}）：{last_error}",
                timeout.as_millis()
            ));
        }
        // 最后一次睡眠不超过剩余时间，保证整体不会明显超过 timeout。
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(TARGET_POLL_INTERVAL.min(remaining));
    }
}

/* ============================================================ CDP 协议封装 */

/// 纯函数：构造 JSON-RPC 请求信封。`params` 为 null 时归一成空对象（CDP 要求 params 是对象）。
fn build_request(id: u64, method: &str, params: Value) -> Value {
    let params = if params.is_null() { json!({}) } else { params };
    json!({
        "id": id,
        "method": method,
        "params": params,
    })
}

/// 纯函数：把 CDP 响应里的 `error` 对象转成中文错误信息，保留错误码、原文与 data。
fn format_cdp_error(method: &str, error: &Value) -> String {
    let code = error.get("code").and_then(Value::as_i64);
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("未知错误");
    let data = error
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match (code, data) {
        (Some(c), Some(d)) => format!("CDP 调用 {method} 失败（错误码 {c}）：{message}；详情：{d}"),
        (Some(c), None) => format!("CDP 调用 {method} 失败（错误码 {c}）：{message}"),
        (None, Some(d)) => format!("CDP 调用 {method} 失败：{message}；详情：{d}"),
        (None, None) => format!("CDP 调用 {method} 失败：{message}"),
    }
}

/// 纯函数：把 `exceptionDetails` 转成中文错误信息。优先取异常对象的 description（含堆栈）。
fn format_js_exception(details: &Value) -> String {
    let description = details
        .pointer("/exception/description")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let text = details
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let value = details
        .pointer("/exception/value")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let message = match (description, text, value) {
        (Some(d), _, _) => d.to_string(),
        (None, Some(t), Some(v)) if v != t => format!("{t}（{v}）"),
        (None, Some(t), _) => t.to_string(),
        (None, None, Some(v)) => v.to_string(),
        (None, None, None) => "未知异常".to_string(),
    };
    format!("页面脚本执行异常：{message}")
}

/// 纯函数：解析 `Runtime.evaluate` 的响应。
/// 返回 JS 求值结果（`result.value`）；`undefined` 或无值可序列化时返回 `Null`；
/// `unserializableValue`（NaN / Infinity / -0 / BigInt）以字符串返回；
/// 有 `exceptionDetails` 时转成中文错误。
fn evaluate_result_value(response: &Value) -> Result<Value, String> {
    if let Some(details) = response.get("exceptionDetails").filter(|d| !d.is_null()) {
        return Err(format_js_exception(details));
    }
    let Some(remote) = response.get("result").filter(|r| !r.is_null()) else {
        return Ok(Value::Null);
    };
    if let Some(value) = remote.get("value") {
        return Ok(value.clone());
    }
    if let Some(unserializable) = remote.get("unserializableValue").and_then(Value::as_str) {
        return Ok(Value::String(unserializable.to_string()));
    }
    Ok(Value::Null)
}

/// 纯函数：`Runtime.evaluate` 参数。
fn evaluate_params(expression: &str, await_promise: bool) -> Value {
    json!({
        "expression": expression,
        "returnByValue": true,
        "awaitPromise": await_promise,
    })
}

/// 纯函数：一次点击对应的三条 `Input.dispatchMouseEvent` 事件（移动 → 按下 → 抬起）。
/// 按下 / 抬起使用左键、clickCount 1；按下时 buttons=1、抬起时 buttons=0。
fn click_event_params(x: f64, y: f64) -> Vec<Value> {
    vec![
        json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0 }),
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 }),
        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1 }),
    ]
}

/// 按键的 CDP 参数信息（按 US 键盘布局推算，和 Electron 版 `keyInfoForKey` 保持一致）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyInfo {
    /// `key` 字段：Enter、ArrowLeft、a、A、5 等。
    key: String,
    /// `code` 字段：物理键位（KeyA、Digit5、Period 等）。
    code: String,
    /// `windowsVirtualKeyCode` / `nativeVirtualKeyCode`。
    virtual_key_code: u32,
    /// `keyDown` 时携带的 `text`（Enter 为 `\r`，可打印字符为字符本身）；功能键为 None。
    text: Option<String>,
}

/// 具名常用键。
fn named_key_info(key: &str) -> Option<KeyInfo> {
    let (canonical, code, vk, text): (&str, &str, u32, Option<&str>) = match key {
        "Enter" | "Return" => ("Enter", "Enter", 13, Some("\r")),
        "Tab" => ("Tab", "Tab", 9, None),
        "Backspace" => ("Backspace", "Backspace", 8, None),
        "Delete" => ("Delete", "Delete", 46, None),
        "Escape" | "Esc" => ("Escape", "Escape", 27, None),
        "ArrowLeft" | "Left" => ("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowUp" | "Up" => ("ArrowUp", "ArrowUp", 38, None),
        "ArrowRight" | "Right" => ("ArrowRight", "ArrowRight", 39, None),
        "ArrowDown" | "Down" => ("ArrowDown", "ArrowDown", 40, None),
        "Home" => ("Home", "Home", 36, None),
        "End" => ("End", "End", 35, None),
        "PageUp" => ("PageUp", "PageUp", 33, None),
        "PageDown" => ("PageDown", "PageDown", 34, None),
        "Insert" => ("Insert", "Insert", 45, None),
        "Space" | " " => (" ", "Space", 32, Some(" ")),
        _ => return None,
    };
    Some(KeyInfo {
        key: canonical.to_string(),
        code: code.to_string(),
        virtual_key_code: vk,
        text: text.map(str::to_string),
    })
}

/// 纯函数：按键名 → CDP 键位信息。支持具名常用键、F1–F12、ASCII 字母 / 数字及常见标点。
/// 其余返回 `None`（`press_key` 会报中文错误并提示改用 `insert_text`）。
fn key_info(key: &str) -> Option<KeyInfo> {
    if let Some(info) = named_key_info(key) {
        return Some(info);
    }
    if let Some(num) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=12).contains(&num) {
            return Some(KeyInfo {
                key: key.to_string(),
                code: key.to_string(),
                virtual_key_code: 111 + num,
                text: None,
            });
        }
        return None;
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if ch.is_ascii_uppercase() {
        return Some(KeyInfo {
            key: ch.to_string(),
            code: format!("Key{ch}"),
            virtual_key_code: ch as u32,
            text: Some(ch.to_string()),
        });
    }
    if ch.is_ascii_lowercase() {
        let upper = ch.to_ascii_uppercase();
        return Some(KeyInfo {
            key: ch.to_string(),
            code: format!("Key{upper}"),
            virtual_key_code: upper as u32,
            text: Some(ch.to_string()),
        });
    }
    if ch.is_ascii_digit() {
        return Some(KeyInfo {
            key: ch.to_string(),
            code: format!("Digit{ch}"),
            virtual_key_code: ch as u32,
            text: Some(ch.to_string()),
        });
    }
    let (code, vk): (&str, u32) = match ch {
        '.' => ("Period", 190),
        ',' => ("Comma", 188),
        '-' => ("Minus", 189),
        '=' => ("Equal", 187),
        ';' => ("Semicolon", 186),
        '\'' => ("Quote", 222),
        '/' => ("Slash", 191),
        '\\' => ("Backslash", 220),
        '[' => ("BracketLeft", 219),
        ']' => ("BracketRight", 221),
        '`' => ("Backquote", 192),
        _ => return None,
    };
    Some(KeyInfo {
        key: ch.to_string(),
        code: code.to_string(),
        virtual_key_code: vk,
        text: Some(ch.to_string()),
    })
}

/// 纯函数：构造 `Input.dispatchKeyEvent` 参数。`down=true` 为 keyDown（带 text），否则 keyUp。
fn key_event_params(key: &str, down: bool) -> Result<Value, String> {
    let info = key_info(key).ok_or_else(|| format!("不支持的按键：{key:?}（文本输入请用 insert_text）"))?;
    let mut params = json!({
        "type": if down { "keyDown" } else { "keyUp" },
        "key": info.key,
        "code": info.code,
        "windowsVirtualKeyCode": info.virtual_key_code,
        "nativeVirtualKeyCode": info.virtual_key_code,
    });
    if down {
        if let Some(text) = &info.text {
            params["text"] = json!(text);
            params["unmodifiedText"] = json!(text);
        }
    }
    Ok(params)
}

/// 同步 CDP 客户端：直接对浏览器页面的 `webSocketDebuggerUrl` 说话。
///
/// 只支持 `ws://`（DevTools 调试地址就在本机）；Cargo.toml 里的 tungstenite 没有启用 TLS
/// feature，因此 `wss://` 会在 [`CdpClient::connect`] 阶段返回中文错误。
///
/// `call` 只读取与本次请求 id 匹配的响应：期间到达的事件消息（无 id）会被跳过丢弃。
/// 这意味着调用方不能依赖 CDP 事件通知（如 `Page.loadEventFired`），页面加载状态请用
/// `evaluate("document.readyState", false)` 之类的轮询判断。
pub struct CdpClient {
    stream: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    timeout: Duration,
}

impl CdpClient {
    /// 连接页面的 WebSocket 调试地址（`ws://127.0.0.1:<port>/devtools/page/<id>`）。
    /// 读写超时默认 30 秒。
    pub fn connect(ws_url: &str) -> Result<Self, String> {
        Self::connect_with_timeout(ws_url, DEFAULT_CALL_TIMEOUT)
    }

    /// 同 [`CdpClient::connect`]，但可指定单次读写的超时时间（必须大于 0）。
    /// 注意：建连与握手本身走 `tungstenite::connect`，没有单独的连接超时。
    pub fn connect_with_timeout(ws_url: &str, timeout: Duration) -> Result<Self, String> {
        if timeout.is_zero() {
            return Err("CDP 超时时间必须大于 0".to_string());
        }
        let (stream, _response) =
            tungstenite::connect(ws_url).map_err(|e| format!("连接浏览器调试通道失败（{ws_url}）：{e}"))?;
        let mut client = Self {
            stream,
            next_id: 1,
            timeout,
        };
        client.apply_stream_timeout();
        Ok(client)
    }

    /// 把读写超时写到下层 TcpStream 上：否则响应丢失时 `read()` 会永远阻塞后台线程。
    fn apply_stream_timeout(&mut self) {
        // 只匹配 Plain：当前依赖图没有启用 tungstenite 的 TLS feature；
        // 用 if let 而不是穷举 match，其他 crate 若打开了 TLS feature 也能编译。
        if let MaybeTlsStream::Plain(tcp) = self.stream.get_mut() {
            let _ = tcp.set_read_timeout(Some(self.timeout));
            let _ = tcp.set_write_timeout(Some(self.timeout));
            let _ = tcp.set_nodelay(true);
        }
    }

    /// 发送一条 CDP 命令并等待匹配 id 的响应，返回响应里的 `result` 对象（缺失时为 Null）。
    ///
    /// - `id` 每次调用自增；
    /// - 等待期间收到的事件消息（没有 `id`）与过期响应一律跳过；
    /// - 浏览器返回 `error` 时转成中文错误（保留错误码与原始 message）；
    /// - 尚未收到响应时，等待超过超时时间返回中文超时错误。
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let request = build_request(id, method, params);
        let payload = serde_json::to_string(&request)
            .map_err(|e| format!("序列化 CDP 请求失败（{method}）：{e}"))?;
        self.stream
            .send(tungstenite::Message::text(payload))
            .map_err(|e| format!("发送 CDP 请求失败（{method}）：{e}"))?;

        loop {
            let message = match self.stream.read() {
                Ok(m) => m,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    return Err(format!(
                        "等待 CDP 响应超时（{} 秒，方法 {method}）",
                        self.timeout.as_secs_f64()
                    ));
                }
                Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::AlreadyClosed) => {
                    return Err(format!("CDP 连接已关闭，无法完成 {method}（浏览器可能已退出）"));
                }
                Err(e) => return Err(format!("读取 CDP 响应失败（{method}）：{e}")),
            };
            match message {
                tungstenite::Message::Text(text) => {
                    let value: Value = serde_json::from_str(&text)
                        .map_err(|e| format!("解析 CDP 响应失败（{method}）：{e}"))?;
                    // 没有 id 的是事件消息；id 不同的多半是此前超时请求的迟到响应。都跳过。
                    if value.get("id").and_then(Value::as_u64) != Some(id) {
                        continue;
                    }
                    if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
                        return Err(format_cdp_error(method, error));
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
                tungstenite::Message::Close(frame) => {
                    let detail = frame.map(|f| format!("：{f}")).unwrap_or_default();
                    return Err(format!("CDP 连接被浏览器关闭{detail}（方法 {method}）"));
                }
                // Ping 由 tungstenite 在后续读写时自动回 Pong；Pong / Binary / Frame 与当前请求无关。
                _ => continue,
            }
        }
    }

    /// `Runtime.evaluate`：`returnByValue: true`，返回 JS 值（undefined → Null）。
    /// 页面脚本抛异常（或 await 的 Promise 被 reject）时，把 `exceptionDetails` 转成中文错误。
    pub fn evaluate(&mut self, expression: &str, await_promise: bool) -> Result<Value, String> {
        let response = self.call("Runtime.evaluate", evaluate_params(expression, await_promise))?;
        evaluate_result_value(&response)
    }

    /// 打开 Page 域并导航到 `url`。`Page.navigate` 返回 `errorText` 时视为失败。
    /// 本方法只负责发起导航，不等待页面加载完成。
    pub fn navigate(&mut self, url: &str) -> Result<(), String> {
        self.call("Page.enable", json!({}))?;
        let response = self.call("Page.navigate", json!({ "url": url }))?;
        if let Some(error_text) = response
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Err(format!("页面导航失败（{url}）：{error_text}"));
        }
        Ok(())
    }

    /// `Input.insertText`：向当前焦点元素插入文本。
    /// ★ 受控组件（React / Vue 等）必须走这条路径；直接改 `el.value` 不会触发框架状态更新。
    /// 注意：页面焦点不在输入框时文本会落空；未选中旧内容时是追加而非替换。
    pub fn insert_text(&mut self, text: &str) -> Result<(), String> {
        self.call("Input.insertText", json!({ "text": text }))
            .map(|_| ())
    }

    /// 在顶层页面视口坐标 `(x, y)` 处单击：mouseMoved → mousePressed → mouseReleased，左键、clickCount 1。
    /// 坐标为顶层视口 CSS 像素；iframe 内的坐标需由调用方先换算到顶层（跨域 iframe 不可直接发事件）。
    pub fn click(&mut self, x: f64, y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err(format!("点击坐标无效：({x}, {y})"));
        }
        for event in click_event_params(x, y) {
            self.call("Input.dispatchMouseEvent", event)?;
        }
        Ok(())
    }

    /// `Ctrl+A` 全选按键参数（`modifiers: 2` = Ctrl，不带 `text` 避免插入字母 `a`）。
    fn select_all_key_events() -> [Value; 2] {
        [
            json!({
                "type": "keyDown",
                "key": "a",
                "code": "KeyA",
                "windowsVirtualKeyCode": 65,
                "nativeVirtualKeyCode": 65,
                "modifiers": 2,
            }),
            json!({
                "type": "keyUp",
                "key": "a",
                "code": "KeyA",
                "windowsVirtualKeyCode": 65,
                "nativeVirtualKeyCode": 65,
                "modifiers": 2,
            }),
        ]
    }

    /// 模拟一次按键：`keyDown` + `keyUp`，带 `windowsVirtualKeyCode` / `nativeVirtualKeyCode`。
    /// 支持 Enter、Tab、Esc、方向键、Backspace、Delete、Home/End/PageUp/PageDown、F1–F12、
    /// 空格与 ASCII 字母 / 数字 / 常见标点；不支持的键返回中文错误。
    /// 不支持修饰键组合（如 Ctrl+A）：那需要 `modifiers` 字段，本方法未暴露。
    pub fn press_key(&mut self, key: &str) -> Result<(), String> {
        let down = key_event_params(key, true)?;
        let up = key_event_params(key, false)?;
        self.call("Input.dispatchKeyEvent", down)?;
        self.call("Input.dispatchKeyEvent", up)?;
        Ok(())
    }

    /// 全选并清空当前聚焦输入框（`Ctrl+A` + `Backspace`）。
    ///
    /// 对 `input[type="number"]`（如七天网络 5.0 分数框）同样有效——`el.select()` 在
    /// 部分浏览器上对 number 输入框静默失效，直接 `insert_text` 会拼接成 `08`/`88`。
    pub fn select_all_and_clear(&mut self) -> Result<(), String> {
        for ev in Self::select_all_key_events() {
            self.call("Input.dispatchKeyEvent", ev)?;
        }
        self.press_key("Backspace")
    }

    /// `Page.captureScreenshot`（PNG），返回图片的 base64 字符串（不含 `data:` 前缀）。
    pub fn screenshot_base64(&mut self) -> Result<String, String> {
        let response = self.call("Page.captureScreenshot", json!({ "format": "png" }))?;
        response
            .get("data")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "页面截图失败：CDP 响应缺少 data 字段".to_string())
    }

    /// 读取当前顶层页面的地址（`location.href`）。
    pub fn page_url(&mut self) -> Result<String, String> {
        let value = self.evaluate("location.href", false)?;
        value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "读取当前页面地址失败：location.href 的返回值不是字符串".to_string())
    }

    /// 通过 `Target.getTargets` 列出当前所有 target（返回 `targetInfos` 数组，每项含
    /// targetId / type / title / url / attached / openerId 等字段）。
    /// 注：该调用在页面级 WebSocket 上是否被所有 Chrome / Edge 版本接受，未在真机验证；
    /// 只需要调试 HTTP 端口时可用模块级 [`list_targets`]。
    pub fn targets(&mut self) -> Result<Vec<Value>, String> {
        let response = self.call("Target.getTargets", json!({}))?;
        response
            .get("targetInfos")
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| "读取浏览器 target 列表失败：CDP 响应缺少 targetInfos 数组".to_string())
    }
}

/* ============================================================ URL 归一化 */

/// 合法 scheme 的字符集：ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )。
fn is_valid_scheme_text(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// 判断字符串是否已带显式协议。
///
/// 难点在 `localhost:8000` / `example.com:8080`：按 RFC 3986 的 scheme 语法它们也能被读成
/// “scheme 为 localhost / example.com”，但用户显然想表达的是“主机:端口”。所以：
/// - `xxx://...`：scheme 合法即视为显式协议；
/// - 没有 `//` 的 `xxx:...`：只有已知的浏览器内部页 / 数据 / 邮件等 scheme 才算，
///   避免把 `host:port` 误判成协议。
fn has_explicit_scheme(s: &str) -> bool {
    if let Some(idx) = s.find("://") {
        return is_valid_scheme_text(&s[..idx]);
    }
    if let Some((scheme, _)) = s.split_once(':') {
        if is_valid_scheme_text(scheme) {
            let lower = scheme.to_ascii_lowercase();
            return matches!(
                lower.as_str(),
                "about"
                    | "data"
                    | "javascript"
                    | "mailto"
                    | "blob"
                    | "file"
                    | "view-source"
                    | "chrome"
                    | "edge"
                    | "devtools"
                    | "chrome-extension"
                    | "edge-extension"
                    | "ms-browser-extension"
            );
        }
    }
    false
}

/// 校验“补上 `https://` 之后”是否是一个语法上可接受的网址。
/// 只用于判定，最终返回的是 `https://<原文>` 而不是 `Url::parse` 重新序列化的结果
///（后者会给 `https://example.com` 多加一个结尾 `/`，也会改写主机大小写）。
fn is_valid_https_candidate(s: &str) -> bool {
    if s.is_empty() || s.starts_with('/') || s.ends_with(':') {
        return false;
    }
    // 空白 / 控制字符 / 反斜杠（Windows 路径）都不是裸域名的一部分。
    if s.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
        return false;
    }
    // `C:/Users/...` 这类盘符路径不是网址。
    let bytes = s.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return false;
    }
    match Url::parse(&format!("https://{s}")) {
        Ok(url) => url.host_str().map(|h| !h.is_empty()).unwrap_or(false),
        Err(_) => false,
    }
}

/// 归一化用户输入的网址：
/// - 先 `trim`，空串返回空串；
/// - 已带显式协议（`http://`、`https://`、`file://`、`about:`、`chrome://` 等）原样返回；
/// - `//host/path` 补成 `https://host/path`；
/// - 其余（裸域名、`host:port`、`IP:port` 等）在语法合法时补 `https://` 前缀；
/// - 无效输入（含空白、非法端口、`http://` 这类残缺协议等）原样返回（去除首尾空白后的原文）。
///
/// 只做补全与粗略校验，不校验域名能否解析、也不改写路径。
pub fn normalize_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if has_explicit_scheme(s) {
        return s.to_string();
    }
    if let Some(rest) = s.strip_prefix("//") {
        return if is_valid_https_candidate(rest) {
            format!("https://{rest}")
        } else {
            s.to_string()
        };
    }
    if is_valid_https_candidate(s) {
        format!("https://{s}")
    } else {
        s.to_string()
    }
}

/* ============================================================ 单元测试 */

#[cfg(test)]
mod tests {
    /// 浏览器的调试端口在响应后不会关闭连接。这里起一个同样行为的服务器，
    /// 钉住"按 Content-Length 读完就返回"，防止回退成等连接关闭的写法。
    #[test]
    fn http_get_returns_when_server_keeps_connection_open() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let body = br#"[{"type":"page","webSocketDebuggerUrl":"ws://127.0.0.1:1/devtools/page/x","url":"about:blank"}]"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let mut stream0 = stream.try_clone().unwrap();
                std::thread::spawn(move || {
                    let _ = stream0.read(&mut [0u8; 1024]);
                    let _ = stream0.write_all(head.as_bytes());
                    let _ = stream0.write_all(body);
                    let _ = stream0.flush();
                    // 保持连接 2 秒不关，模拟浏览器的 keep-alive。
                    std::thread::sleep(Duration::from_secs(2));
                });
            }
        });
        let started = std::time::Instant::now();
        let targets = http_get_json_list(port, Duration::from_millis(800)).expect("服务器不关连接也应当读到响应");
        assert!(started.elapsed() < Duration::from_secs(1), "不应等到连接关闭");
        assert_eq!(targets.len(), 1);
    }

    /// 分块编码 + 保持连接：应读到结束分块就返回。
    #[test]
    fn http_get_handles_chunked_body_with_keep_alive() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut stream0 = stream.try_clone().unwrap();
                std::thread::spawn(move || {
                    let _ = stream0.read(&mut [0u8; 1024]);
                    // 响应体 [{"type":"page"}] 共 17 字节，分成 12 + 5 两个分块。
                    let response = concat!(
                        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
                        "c\r\n[{\"type\":\"pa\r\n",
                        "5\r\nge\"}]\r\n",
                        "0\r\n\r\n"
                    );
                    let _ = stream0.write_all(response.as_bytes());
                    let _ = stream0.flush();
                    std::thread::sleep(Duration::from_secs(2));
                });
            }
        });
        let started = std::time::Instant::now();
        let targets = http_get_json_list(port, Duration::from_millis(800)).expect("分块响应应当被读完");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(targets[0]["type"], "page");
    }

    use super::*;

    /* ---------------------------------------------------------- normalize_url */

    #[test]
    fn normalize_url_adds_https_to_bare_domains() {
        assert_eq!(normalize_url("example.com"), "https://example.com");
        assert_eq!(normalize_url("www.example.com"), "https://www.example.com");
        assert_eq!(
            normalize_url("example.com/a/b?x=1&y=2#top"),
            "https://example.com/a/b?x=1&y=2#top"
        );
    }

    #[test]
    fn normalize_url_trims_surrounding_whitespace() {
        assert_eq!(normalize_url("  example.com  "), "https://example.com");
        assert_eq!(
            normalize_url("\t https://example.com/x \r\n"),
            "https://example.com/x"
        );
        assert_eq!(normalize_url("   "), "");
        assert_eq!(normalize_url(""), "");
    }

    #[test]
    fn normalize_url_keeps_existing_schemes() {
        for url in [
            "http://example.com",
            "https://example.com/a?b=c#d",
            "HTTP://EXAMPLE.COM",
            "ftp://example.com/x",
            "file:///C:/Users/me/index.html",
            "about:blank",
            "chrome://settings",
            "edge://version",
            "data:text/plain,hi",
            "javascript:void(0)",
            "mailto:someone@example.com",
            "ws://127.0.0.1:9222/devtools/page/ABC",
        ] {
            assert_eq!(normalize_url(url), url, "已有协议的地址不应被改写：{url}");
        }
        // 前后空白照样去掉
        assert_eq!(normalize_url("  about:blank  "), "about:blank");
        assert_eq!(normalize_url("  chrome://settings  "), "chrome://settings");
    }

    #[test]
    fn normalize_url_treats_host_and_port_as_scheme_less() {
        // 按 RFC 的 scheme 语法，localhost / example.com 也能被读成 scheme，但这里必须当成主机。
        assert_eq!(normalize_url("localhost:8000"), "https://localhost:8000");
        assert_eq!(
            normalize_url("127.0.0.1:8080/login"),
            "https://127.0.0.1:8080/login"
        );
        assert_eq!(
            normalize_url("example.com:8443/path"),
            "https://example.com:8443/path"
        );
        assert_eq!(normalize_url("[::1]:8000"), "https://[::1]:8000");
    }

    #[test]
    fn normalize_url_supports_protocol_relative_input() {
        assert_eq!(normalize_url("//example.com/x"), "https://example.com/x");
        assert_eq!(normalize_url("  //example.com  "), "https://example.com");
        assert_eq!(normalize_url("//"), "//");
    }

    #[test]
    fn normalize_url_returns_invalid_input_unchanged() {
        for raw in [
            "not a url",
            "http://",
            "https://exa mple.com",
            "example.com:notaport",
            "example.com:",
            "://missing-scheme",
            "exa\tmple.com",
            "C:/Users/me/index.html",
            r"C:\Users\me\index.html",
            "?only-query",
            "#only-fragment",
            ":",
        ] {
            assert_eq!(normalize_url(raw), raw, "无效输入应原样返回：{raw:?}");
        }
        // 「原样」是 trim 之后、不合法部分保留
        assert_eq!(normalize_url("  not a url  "), "not a url");
    }

    /* -------------------------------------------------------- 浏览器候选路径 */

    fn fake_env(name: &str) -> Option<OsString> {
        match name {
            "ProgramFiles" => Some(OsString::from(r"C:\Program Files")),
            "ProgramFiles(x86)" => Some(OsString::from(r"C:\Program Files (x86)")),
            "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\me\AppData\Local")),
            // 模拟 ProgramW6432 等不存在的情况：应被安全跳过
            _ => None,
        }
    }

    #[test]
    fn browser_candidates_cover_common_windows_locations() {
        let program_files = PathBuf::from(r"C:\Program Files");
        let program_files_x86 = PathBuf::from(r"C:\Program Files (x86)");
        let local_app_data = PathBuf::from(r"C:\Users\me\AppData\Local");

        let chrome = collect_browser_candidates(BrowserKernel::Chrome, &fake_env, None);
        assert_eq!(
            chrome,
            vec![
                program_files
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
                program_files_x86
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
                local_app_data
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            ]
        );

        let edge = collect_browser_candidates(BrowserKernel::Edge, &fake_env, None);
        assert_eq!(edge.len(), 3);
        assert_eq!(
            edge[0],
            program_files
                .join("Microsoft")
                .join("Edge")
                .join("Application")
                .join("msedge.exe")
        );
        assert_eq!(
            edge[1],
            program_files_x86
                .join("Microsoft")
                .join("Edge")
                .join("Application")
                .join("msedge.exe")
        );
        assert_eq!(
            edge[2],
            local_app_data
                .join("Microsoft")
                .join("Edge")
                .join("Application")
                .join("msedge.exe")
        );
        assert!(edge.iter().all(|p| p.ends_with("msedge.exe")));
    }

    #[test]
    fn browser_candidates_tolerate_missing_env_and_use_path_fallback() {
        // 所有环境变量都不存在：不 panic，仅剩 PATH 候选
        let none = collect_browser_candidates(BrowserKernel::Chrome, &|_| None, None);
        assert!(none.is_empty());

        let path_value = std::env::join_paths([Path::new("first-dir"), Path::new("second-dir")]).unwrap();
        let from_path = collect_browser_candidates(BrowserKernel::Edge, &fake_env, Some(path_value));
        assert_eq!(from_path.len(), 5); // 3 个常见目录 + 2 个 PATH 目录
        assert_eq!(from_path[3], Path::new("first-dir").join("msedge.exe"));
        assert_eq!(from_path[4], Path::new("second-dir").join("msedge.exe"));
        assert!(from_path
            .iter()
            .all(|p| !p.ends_with("chrome.exe")));

        // 空字符串环境变量 / PATH 里的空项都应跳过
        let empty_env = |name: &str| -> Option<OsString> {
            match name {
                "ProgramFiles" => Some(OsString::new()),
                _ => None,
            }
        };
        let empty_path = std::env::join_paths([Path::new(""), Path::new("only-dir")]).unwrap();
        let candidates = collect_browser_candidates(BrowserKernel::Chrome, &empty_env, Some(empty_path));
        assert_eq!(candidates, vec![Path::new("only-dir").join("chrome.exe")]);
    }

    /* -------------------------------------------------------- 启动参数 */

    #[test]
    fn browser_args_include_required_flags_and_profile() {
        let args = browser_args(
            "https://example.com/login",
            Path::new(r"C:\Temp\exam profile"),
            9333,
        );
        let strs: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(strs[0], "--remote-debugging-port=9333");
        assert_eq!(strs[1], r"--user-data-dir=C:\Temp\exam profile");
        assert!(strs.iter().any(|a| a == "--no-first-run"));
        assert!(strs.iter().any(|a| a == "--no-default-browser-check"));
        assert!(strs.iter().any(|a| a == "--remote-allow-origins=*"));
        assert!(strs.iter().any(|a| a == "--new-window"));
        assert_eq!(strs.last().map(String::as_str), Some("https://example.com/login"));
        // 所有参数都是单个 arg：目录里的空格不会被拆成两个参数
        // 共 6 个固定 flag + 1 个 url
        assert_eq!(strs.len(), 7);
    }

    #[test]
    fn browser_args_drop_empty_url() {
        let args = browser_args("   ", Path::new("profile"), 9222);
        let strs: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        // 空 url 不追加，只剩 6 个固定 flag
        assert_eq!(strs.len(), 6);
        assert_eq!(strs[0], "--remote-debugging-port=9222");
        assert_eq!(strs[1], "--user-data-dir=profile");
        assert!(!strs.iter().any(|a| a.trim().is_empty()));
    }

    /* -------------------------------------------------------- HTTP 解析与 target 选择 */

    #[test]
    fn parse_http_response_handles_content_length() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n[]";
        let (status, body) = parse_http_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"[]");

        // 多读到的字节（例如尾部垃圾）按 Content-Length 截断
        let extra = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]extra";
        let (_, body) = parse_http_response(extra).unwrap();
        assert_eq!(body, b"[]");

        let truncated = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n[]";
        assert!(parse_http_response(truncated).is_err());
        assert!(parse_http_response(b"no header terminator").is_err());
        let bad_status = b"NOT-HTTP\r\n\r\n";
        assert!(parse_http_response(bad_status).is_err());
    }

    #[test]
    fn parse_http_response_handles_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"[]");

        let raw_with_ext = b"HTTP/1.1 200 OK\r\ntransfer-encoding: Chunked\r\n\r\n5;foo=bar\r\nhello\r\n0\r\n\r\n";
        let (_, body) = parse_http_response(raw_with_ext).unwrap();
        assert_eq!(body, b"hello");

        let truncated = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhe";
        assert!(parse_http_response(truncated).is_err());
    }

    #[test]
    fn pick_page_ws_url_prefers_external_page() {
        let targets = vec![
            json!({"type": "service_worker", "url": "https://exam.example/sw.js", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/SW"}),
            json!({"type": "page", "url": "chrome://newtab/", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/NEWTAB"}),
            json!({"type": "page", "url": "https://exam.example/grade", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/EXAM"}),
            json!({"type": "page", "url": "devtools://devtools/bundled/inspector.html", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/DT"}),
        ];
        assert_eq!(
            pick_page_ws_url(&targets).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/EXAM")
        );

        // 目标顺序反过来也应挑到非内部页
        let reordered = vec![targets[2].clone(), targets[1].clone()];
        assert_eq!(
            pick_page_ws_url(&reordered).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/EXAM")
        );

        // 只有内部页可退而求其次
        assert_eq!(
            pick_page_ws_url(&targets[1..2]).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/NEWTAB")
        );

        // about:blank 与真实页并存时优先真实页；allow_fallback=false 时不抓 about:blank
        let blank_and_real = vec![
            json!({"type": "page", "url": "about:blank", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/BLANK"}),
            json!({"type": "page", "url": "https://yj5.7net.cc/#/marking", "webSocketDebuggerUrl": "ws://127.0.0.1:9222/devtools/page/REAL"}),
        ];
        assert_eq!(
            pick_page_ws_url_with_mode(&blank_and_real, false).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/REAL")
        );
        assert_eq!(
            pick_page_ws_url_with_mode(&blank_and_real[..1], false),
            None
        );
        assert_eq!(
            pick_page_ws_url_with_mode(&blank_and_real[..1], true).as_deref(),
            Some("ws://127.0.0.1:9222/devtools/page/BLANK")
        );
        assert!(is_blank_or_internal_url(""));
        assert!(is_blank_or_internal_url("about:blank"));
        assert!(is_blank_or_internal_url("edge://newtab/"));
        assert!(!is_blank_or_internal_url("https://www.7net.cc"));
        assert!(!is_blank_or_internal_url("file:///tmp/test.html"));

        #[cfg(windows)]
        {
            assert_eq!(
                parse_app_path_value("  \"C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe\"  "),
                Some(PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"))
            );
            assert_eq!(parse_app_path_value("   \"\"  "), None);
        }

        // 没有 page / 缺少 webSocketDebuggerUrl / 空数组 → None
        assert_eq!(pick_page_ws_url(&targets[..1]), None);
        let no_ws = vec![json!({"type": "page", "url": "https://exam.example/"})];
        assert_eq!(pick_page_ws_url(&no_ws), None);
        let empty_ws = vec![json!({"type": "page", "url": "https://exam.example/", "webSocketDebuggerUrl": ""})];
        assert_eq!(pick_page_ws_url(&empty_ws), None);
        assert_eq!(pick_page_ws_url(&[]), None);
    }

    #[test]
    fn wait_for_page_target_times_out_with_chinese_error() {
        // 占一个端口再释放，确保该端口上没有调试服务在监听
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let started = Instant::now();
        let error = wait_for_page_target(port, Duration::from_millis(150)).unwrap_err();
        assert!(error.contains("超时"), "错误信息应说明超时：{error}");
        assert!(error.contains(&port.to_string()), "错误信息应带端口：{error}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "等待时间不应明显超出 timeout：{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn free_port_returns_bindable_local_port() {
        let port = free_port().expect("应能绑定 127.0.0.1:0 获取空闲端口");
        assert!(port > 0);
        assert!(
            TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "free_port 返回的端口应可再次绑定"
        );
    }

    /* -------------------------------------------------------- JSON-RPC 信封与错误 */

    #[test]
    fn build_request_envelope_has_id_method_and_params() {
        let request = build_request(7, "Runtime.evaluate", json!({"expression": "1 + 1"}));
        assert_eq!(request["id"], 7);
        assert_eq!(request["method"], "Runtime.evaluate");
        assert_eq!(request["params"]["expression"], "1 + 1");

        // params 为 null 时归一成空对象
        let request = build_request(8, "Page.enable", Value::Null);
        assert_eq!(request["id"], 8);
        assert_eq!(request["params"], json!({}));
        assert!(request["params"].is_object());
    }

    #[test]
    fn format_cdp_error_includes_method_code_and_details() {
        let error = json!({"code": -32601, "message": "'Foo.bar' wasn't found"});
        let message = format_cdp_error("Foo.bar", &error);
        assert!(message.contains("CDP 调用 Foo.bar 失败"), "{message}");
        assert!(message.contains("-32601"), "{message}");
        assert!(message.contains("'Foo.bar' wasn't found"), "{message}");

        let with_data = json!({"code": -32000, "message": "Cannot navigate", "data": "net::ERR_NAME_NOT_RESOLVED"});
        let message = format_cdp_error("Page.navigate", &with_data);
        assert!(message.contains("Page.navigate"), "{message}");
        assert!(message.contains("Cannot navigate"), "{message}");
        assert!(message.contains("net::ERR_NAME_NOT_RESOLVED"), "{message}");

        let bare = json!({"message": "boom"});
        assert!(format_cdp_error("X.y", &bare).contains("boom"));
        assert!(format_cdp_error("X.y", &json!({})).contains("未知错误"));
    }

    /* -------------------------------------------------------- evaluate 参数与结果 */

    #[test]
    fn evaluate_params_request_by_value_and_await_promise() {
        let params = evaluate_params("document.title", true);
        assert_eq!(params["expression"], "document.title");
        assert_eq!(params["returnByValue"], true);
        assert_eq!(params["awaitPromise"], true);

        let params = evaluate_params("1 + 1", false);
        assert_eq!(params["awaitPromise"], false);
        assert_eq!(params["returnByValue"], true);
        assert_eq!(params.as_object().unwrap().len(), 3);
    }

    #[test]
    fn evaluate_result_extracts_value_or_null() {
        assert_eq!(
            evaluate_result_value(&json!({"result": {"type": "string", "value": "hello"}})).unwrap(),
            json!("hello")
        );
        assert_eq!(
            evaluate_result_value(&json!({"result": {"type": "number", "value": 42}})).unwrap(),
            json!(42)
        );
        assert_eq!(
            evaluate_result_value(&json!({"result": {"type": "object", "value": {"a": [1, 2]}}})).unwrap(),
            json!({"a": [1, 2]})
        );
        // null 是合法的求值结果
        assert_eq!(
            evaluate_result_value(&json!({"result": {"type": "object", "subtype": "null", "value": null}})).unwrap(),
            Value::Null
        );
        // undefined：result 没有 value 字段
        assert_eq!(
            evaluate_result_value(&json!({"result": {"type": "undefined"}})).unwrap(),
            Value::Null
        );
        // 没有 result 字段
        assert_eq!(evaluate_result_value(&json!({})).unwrap(), Value::Null);
        // 不可序列化的数值以字符串返回
        assert_eq!(
            evaluate_result_value(&json!({"result": {"type": "number", "unserializableValue": "NaN"}})).unwrap(),
            json!("NaN")
        );
    }

    #[test]
    fn evaluate_result_converts_exception_details_to_chinese_error() {
        let response = json!({
            "result": {"type": "object", "subtype": "error", "className": "TypeError"},
            "exceptionDetails": {
                "text": "Uncaught",
                "lineNumber": 3,
                "columnNumber": 9,
                "exception": {"type": "object", "subtype": "error", "description": "TypeError: cannot read x\n    at <anonymous>:4:10"}
            }
        });
        let error = evaluate_result_value(&response).unwrap_err();
        assert!(error.starts_with("页面脚本执行异常："), "{error}");
        assert!(error.contains("TypeError: cannot read x"), "{error}");

        // 没有 exception.description 时退回 text
        let response = json!({"exceptionDetails": {"text": "Uncaught (in promise) Error: nope"}});
        let error = evaluate_result_value(&response).unwrap_err();
        assert!(error.contains("Uncaught (in promise) Error: nope"), "{error}");

        // 只有 exception.value
        let response = json!({"exceptionDetails": {"text": "", "exception": {"value": "raw thrown string"}}});
        let error = evaluate_result_value(&response).unwrap_err();
        assert!(error.contains("raw thrown string"), "{error}");

        // exceptionDetails 为 null 不应当报错
        let response = json!({"result": {"type": "number", "value": 1}, "exceptionDetails": null});
        assert_eq!(evaluate_result_value(&response).unwrap(), json!(1));
    }

    /* -------------------------------------------------------- 键鼠参数 */

    #[test]
    fn key_info_maps_common_named_keys() {
        let enter = key_info("Enter").unwrap();
        assert_eq!(enter.code, "Enter");
        assert_eq!(enter.virtual_key_code, 13);
        assert_eq!(enter.text.as_deref(), Some("\r"));
        assert_eq!(enter.key, "Enter");

        let cases = [
            ("Tab", "Tab", 9u32),
            ("Backspace", "Backspace", 8),
            ("Delete", "Delete", 46),
            ("Escape", "Escape", 27),
            ("ArrowLeft", "ArrowLeft", 37),
            ("ArrowUp", "ArrowUp", 38),
            ("ArrowRight", "ArrowRight", 39),
            ("ArrowDown", "ArrowDown", 40),
            ("Home", "Home", 36),
            ("End", "End", 35),
            ("PageUp", "PageUp", 33),
            ("PageDown", "PageDown", 34),
            ("F5", "F5", 116),
            ("F12", "F12", 123),
        ];
        for (name, code, vk) in cases {
            let info = key_info(name).unwrap_or_else(|| panic!("应支持按键 {name}"));
            assert_eq!(info.code, code, "{name}");
            assert_eq!(info.virtual_key_code, vk, "{name}");
            assert_eq!(info.text, None, "{name} 不应携带 text");
        }

        // 别名
        assert_eq!(key_info("Return").unwrap().key, "Enter");
        assert_eq!(key_info("Esc").unwrap().key, "Escape");
        assert_eq!(key_info("Left").unwrap().key, "ArrowLeft");

        let space = key_info("Space").unwrap();
        assert_eq!(space.key, " ");
        assert_eq!(space.code, "Space");
        assert_eq!(space.virtual_key_code, 32);
        assert_eq!(space.text.as_deref(), Some(" "));

        assert!(key_info("F13").is_none());
        assert!(key_info("NotAKey").is_none());
        assert!(key_info("").is_none());
        assert!(key_info("中").is_none());
        assert!(key_info("Enter ").is_none());
    }

    #[test]
    fn key_info_characters_use_us_layout_key_codes() {
        let a = key_info("a").unwrap();
        assert_eq!((a.key.as_str(), a.code.as_str(), a.virtual_key_code), ("a", "KeyA", 65));
        assert_eq!(a.text.as_deref(), Some("a"));

        let upper_a = key_info("A").unwrap();
        assert_eq!((upper_a.key.as_str(), upper_a.code.as_str(), upper_a.virtual_key_code), ("A", "KeyA", 65));
        assert_eq!(upper_a.text.as_deref(), Some("A"));

        let five = key_info("5").unwrap();
        assert_eq!((five.code.as_str(), five.virtual_key_code), ("Digit5", 53));
        assert_eq!(five.text.as_deref(), Some("5"));

        let period = key_info(".").unwrap();
        assert_eq!((period.code.as_str(), period.virtual_key_code), ("Period", 190));
        assert_eq!(period.text.as_deref(), Some("."));

        let minus = key_info("-").unwrap();
        assert_eq!((minus.code.as_str(), minus.virtual_key_code), ("Minus", 189));

        // 没有映射的字符（含其他标点、非 ASCII）返回 None，调用方应改用 insert_text
        assert!(key_info("+").is_none());
        assert!(key_info("ab").is_none());
        assert!(key_info("中").is_none());
    }

    #[test]
    fn key_event_params_carry_virtual_key_code_and_text_only_on_key_down() {
        let down = key_event_params("Enter", true).unwrap();
        assert_eq!(down["type"], "keyDown");
        assert_eq!(down["key"], "Enter");
        assert_eq!(down["code"], "Enter");
        assert_eq!(down["windowsVirtualKeyCode"], 13);
        assert_eq!(down["nativeVirtualKeyCode"], 13);
        assert_eq!(down["text"], "\r");
        assert_eq!(down["unmodifiedText"], "\r");

        let up = key_event_params("Enter", false).unwrap();
        assert_eq!(up["type"], "keyUp");
        assert_eq!(up["windowsVirtualKeyCode"], 13);
        assert!(up.get("text").is_none());
        assert!(up.get("unmodifiedText").is_none());

        let [sa_down, sa_up] = CdpClient::select_all_key_events();
        assert_eq!(sa_down["modifiers"], 2);
        assert_eq!(sa_down["code"], "KeyA");
        assert_eq!(sa_down["windowsVirtualKeyCode"], 65);
        assert!(sa_down.get("text").is_none(), "Ctrl+A 不得带 text，避免插入字母 a");
        assert_eq!(sa_up["modifiers"], 2);

        // 功能键 keyDown 不带 text
        let tab_down = key_event_params("Tab", true).unwrap();
        assert_eq!(tab_down["windowsVirtualKeyCode"], 9);
        assert!(tab_down.get("text").is_none());

        // 字符键 keyDown 带 text，vk 为 US 布局键码
        let a_down = key_event_params("a", true).unwrap();
        assert_eq!(a_down["key"], "a");
        assert_eq!(a_down["code"], "KeyA");
        assert_eq!(a_down["windowsVirtualKeyCode"], 65);
        assert_eq!(a_down["text"], "a");

        // 不支持的键给出中文错误
        let error = key_event_params("NotAKey", true).unwrap_err();
        assert!(error.contains("不支持的按键"), "{error}");
    }

    #[test]
    fn click_event_params_dispatch_move_press_release_left_button() {
        let events = click_event_params(120.5, 240.25);
        assert_eq!(events.len(), 3);

        assert_eq!(events[0]["type"], "mouseMoved");
        assert_eq!(events[0]["x"], 120.5);
        assert_eq!(events[0]["y"], 240.25);
        assert_eq!(events[0]["button"], "none");
        assert_eq!(events[0]["buttons"], 0);
        assert!(events[0].get("clickCount").is_none());

        assert_eq!(events[1]["type"], "mousePressed");
        assert_eq!(events[1]["x"], 120.5);
        assert_eq!(events[1]["y"], 240.25);
        assert_eq!(events[1]["button"], "left");
        assert_eq!(events[1]["buttons"], 1);
        assert_eq!(events[1]["clickCount"], 1);

        assert_eq!(events[2]["type"], "mouseReleased");
        assert_eq!(events[2]["x"], 120.5);
        assert_eq!(events[2]["y"], 240.25);
        assert_eq!(events[2]["button"], "left");
        assert_eq!(events[2]["buttons"], 0);
        assert_eq!(events[2]["clickCount"], 1);
    }
}
