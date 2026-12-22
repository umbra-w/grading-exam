//! CDP 真机冒烟测试：证明「驱动系统 Chrome / Edge」这条链路在本机真实可用。
//!
//! 单元测试（`services::cdp` 的 tests 模块）只覆盖了纯函数和本地端口；这里把整条链路
//! 真的跑一遍：
//!
//! 定位浏览器 → 自己以 `--headless=new` 启动（独立临时 profile）→ 拿到 page target 的
//! websocket 地址 → `CdpClient::connect` → 导航到 data: 测试页 → `evaluate` →
//! 聚焦输入框 + `insert_text` 回读 → `click` → `screenshot_base64` → 故意抛异常应返回 `Err`。
//!
//! 两个测试：
//! - [`wait_for_page_target_finds_real_browser_page`]：严格只验公开 API
//!   `wait_for_page_target` 对真实浏览器是否可用（任务步骤 3）。源码有问题时它必须红。
//! - [`cdp_drives_headless_system_browser_end_to_end`]：全链路冒烟。`wait_for_page_target`
//!   失败时改用本文件内置的「按 Content-Length 读取 `/json/list`」回退拿到地址，
//!   把其余步骤在真机上验完，并在输出里醒目标出走的是回退。
//!
//! 约定：
//! - 优先用 Edge，找不到再试 Chrome；两者都没有时打印 `SKIP` 并直接返回，不算失败。
//! - 只用 crate 的公开 API，不碰 `launch_browser`（它不带 headless）。
//! - 浏览器进程与临时 profile 目录由 [`BrowserProcess`] 的 `Drop` 守卫兜底回收。
//! - Windows 上 `free_port()` 释放端口到浏览器真正监听之间有竞态，启动阶段最多重试 3 次。
//!
//! 用 `cargo test --test cdp_live -- --nocapture` 查看每一步的真实结果。

use grading_exam::model::BrowserKernel;
use grading_exam::services::cdp::{self, CdpClient};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 启动阶段（分配端口 → 启动 → 等 target → 连 WebSocket）的最大尝试次数。
const MAX_START_ATTEMPTS: usize = 3;
/// 等待 `page` target 出现的上限。
const TARGET_TIMEOUT: Duration = Duration::from_secs(20);
/// 回退探测时单次 TCP 连接与读写的超时（与源码的 `HTTP_PROBE_TIMEOUT` 相同量级）。
const PROBE_IO_TIMEOUT: Duration = Duration::from_millis(800);
/// 回退探测的轮询间隔。
const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(120);
/// 等 `Browser.close` 之后进程自行退出的上限；超时才强杀。
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// 页面就绪（`readyState == "complete"` 且测试元素存在）的轮询上限。
const PAGE_READY_TIMEOUT: Duration = Duration::from_secs(10);
/// 单次 HTTP 响应的字节上限，防止异常对端把内存吃光。
const MAX_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// 测试页：两个输入框 + 一个点击后改标题的按钮。
const PAGE_HTML: &str = concat!(
    "<!doctype html><html><head><meta charset=\"utf-8\"><title>cdp-live</title></head><body>",
    "<h1>CDP live</h1>",
    "<label>a <input id=\"a\"></label> ",
    "<label>b <input id=\"b\"></label> ",
    "<button id=\"go\" onclick=\"document.title='done'\">go</button>",
    "</body></html>"
);

/* ------------------------------------------------------------ 小工具 */

fn now_ms_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// 把整段 HTML 百分号编码后拼成 data: URL。
///
/// 只保留 URL 安全字符（字母数字与 `-` `_` `~`）；空格、引号、尖括号、`#`、`%` 等
/// 全部编码，避免 data: URL 被这些字符截断或改义。
fn data_url(html: &str) -> String {
    let mut out = String::with_capacity(html.len() * 3);
    for byte in html.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("data:text/html;charset=utf-8,{out}")
}

fn temp_profile_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "ge-cdp-live-{tag}-{}-{}",
        std::process::id(),
        now_ms_stamp()
    ))
}

/// 标准的 base64 解码（`Page.captureScreenshot` 返回标准字母表、无 data: 前缀）。
fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for (i, ch) in text.bytes().enumerate() {
        if matches!(ch, b'=' | b'\n' | b'\r') {
            continue;
        }
        let value = ALPHABET
            .iter()
            .position(|c| *c == ch)
            .ok_or_else(|| format!("第 {} 个字符 {ch:?} 不是标准 base64 字母", i + 1))?;
        acc = (acc << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

/* ------------------------------------------------------------ 浏览器进程守卫 */

/// 一个由本测试启动的浏览器进程 + 它的独立临时 profile。
/// 离开作用域时保证：进程（含子进程）被结束、临时目录被删除。
struct BrowserProcess {
    child: Option<Child>,
    profile_dir: PathBuf,
    port: u16,
}

/// 强杀整棵进程树。实测 `msedge.exe` 启动器会再拉起一个子进程作为真正的浏览器主进程
/// （renderer / gpu 都挂在它下面），只杀启动器会留下孤儿并占着 profile 目录里的文件，
/// 所以 Windows 上先用 `taskkill /T`。
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let killed = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if killed {
            return;
        }
    }
    let _ = child.kill();
}

/// 子进程退出有先后，目录里的文件句柄可能晚几百毫秒才释放：带重试地删除。
fn remove_dir_with_retry(dir: &Path) -> bool {
    for _ in 0..20 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return true,
            Err(_) if dir.exists() => std::thread::sleep(Duration::from_millis(150)),
            Err(_) => return true,
        }
    }
    !dir.exists()
}

impl BrowserProcess {
    /// 按任务约定的参数以 headless 方式启动浏览器。
    fn launch(exe: &Path, port: u16, tag: &str) -> Result<Self, String> {
        let profile_dir = temp_profile_dir(tag);
        std::fs::create_dir_all(&profile_dir).map_err(|e| {
            format!("创建浏览器临时 profile 目录失败（{}）：{e}", profile_dir.display())
        })?;
        let user_data_dir = format!("--user-data-dir={}", profile_dir.display());
        let child = Command::new(exe)
            .arg("--headless=new")
            .arg("--disable-gpu")
            .arg("--no-first-run")
            .arg(format!("--remote-debugging-port={port}"))
            .arg(&user_data_dir)
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                // 启动失败时目录里没有进程占用的文件，立刻清掉。
                let _ = std::fs::remove_dir_all(&profile_dir);
                format!("启动浏览器失败（{}）：{e}", exe.display())
            })?;
        println!(
            "[启动] {}（启动器 pid {}），调试端口 {port}，独立 profile：{}",
            exe.display(),
            child.id(),
            profile_dir.display()
        );
        Ok(Self {
            child: Some(child),
            profile_dir,
            port,
        })
    }

    fn has_exited(&mut self) -> bool {
        matches!(self.child.as_mut().map(|c| c.try_wait()), Some(Ok(Some(_))))
    }

    /// 最多等 `timeout` 让进程自行退出；返回是否已退出。
    fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.has_exited() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// 正常收尾：浏览器已自行退出时只回收目录；否则强杀进程树。
    fn cleanup(&mut self) -> Result<(), String> {
        let mut problems = Vec::new();
        if let Some(mut child) = self.child.take() {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                kill_tree(&mut child);
            }
            if let Err(e) = child.wait() {
                problems.push(format!("等待浏览器进程退出失败：{e}"));
            }
        }
        if self.profile_dir.exists() && !remove_dir_with_retry(&self.profile_dir) {
            problems.push(format!("临时 profile 目录未能删除：{}", self.profile_dir.display()));
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("；"))
        }
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        // 测试 panic 时也要走到这里；收尾错误只打印，不能在 Drop 里再 panic。
        if let Err(e) = self.cleanup() {
            eprintln!("[收尾] 警告：{e}");
        }
    }
}

/* ------------------------------------------------------------ 拿到 page target 的 websocket 地址 */

/// 任务步骤 3 的正规路径：只用公开 API。
fn ws_url_via_public_api(port: u16) -> Result<String, String> {
    cdp::wait_for_page_target(port, TARGET_TIMEOUT)
}

/// 测试内的回退：直连 `127.0.0.1:<port>/json/list`，**按 Content-Length 读取**响应体，
/// 挑一个 `type == "page"` 的 target 的 `webSocketDebuggerUrl`。
///
/// 为什么需要回退：公开 API `wait_for_page_target` 底层用 `read_to_end` 等「连接关闭」，
/// 而 DevTools 的 HTTP 服务响应后保持连接不关，于是每次探测都读超时。回退只做正确的
/// HTTP 读取：先读到头部结束标记，再按 `Content-Length` 把响应体读够。
/// 轮询直到出现 page target 或超时。
fn ws_url_via_content_length_fallback(port: u16) -> Result<String, String> {
    let deadline = Instant::now() + TARGET_TIMEOUT;
    loop {
        let last_error = match probe_json_list(port) {
            Ok(targets) => match pick_page_ws_url(&targets) {
                Some(ws) => return Ok(ws),
                None => format!(
                    "调试端口已响应，但暂时没有带 webSocketDebuggerUrl 的 page target（共 {} 个 target）",
                    targets.len()
                ),
            },
            Err(e) => e,
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "（回退探测）等待浏览器页面调试目标超时（{} 毫秒，端口 {port}）：{last_error}",
                TARGET_TIMEOUT.as_millis()
            ));
        }
        std::thread::sleep(PROBE_POLL_INTERVAL);
    }
}

/// 发一次 `GET /json/list`，按 Content-Length 读完响应体并解析成 JSON 数组。
fn probe_json_list(port: u16) -> Result<Vec<Value>, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_IO_TIMEOUT)
        .map_err(|e| format!("连接 127.0.0.1:{port} 失败：{e}"))?;
    stream
        .set_read_timeout(Some(PROBE_IO_TIMEOUT))
        .map_err(|e| format!("设置读超时失败：{e}"))?;
    stream
        .set_write_timeout(Some(PROBE_IO_TIMEOUT))
        .map_err(|e| format!("设置写超时失败：{e}"))?;
    let request = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("发送请求失败：{e}"))?;
    stream.flush().map_err(|e| format!("发送请求失败：{e}"))?;

    let (status, body) = read_response_by_content_length(&mut stream)?;
    if status != 200 {
        return Err(format!("调试端口返回 HTTP {status}"));
    }
    serde_json::from_slice::<Vec<Value>>(&body).map_err(|e| format!("解析调试目标列表失败：{e}"))
}

/// 只读到「头部 + Content-Length 指定的响应体」为止，不等连接关闭。
fn read_response_by_content_length(stream: &mut TcpStream) -> Result<(u16, Vec<u8>), String> {
    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if raw.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err("响应头超过大小上限".to_string());
        }
        let n = stream.read(&mut buf).map_err(|e| format!("读取响应头失败：{e}"))?;
        if n == 0 {
            return Err("连接在响应头结束前被关闭".to_string());
        }
        raw.extend_from_slice(&buf[..n]);
    };

    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|e| format!("响应头不是合法 UTF-8：{e}"))?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("无法解析状态行：{:?}", head.lines().next()))?;
    let content_length = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .ok_or_else(|| "响应缺少 Content-Length（回退读取只支持定长响应体）".to_string())?;
    if header_end + content_length > MAX_HTTP_RESPONSE_BYTES {
        return Err("响应体超过大小上限".to_string());
    }

    while raw.len() < header_end + content_length {
        let n = stream.read(&mut buf).map_err(|e| format!("读取响应体失败：{e}"))?;
        if n == 0 {
            return Err(format!(
                "连接在响应体读完前被关闭（期望 {content_length} 字节，已读 {}）",
                raw.len() - header_end
            ));
        }
        raw.extend_from_slice(&buf[..n]);
    }
    Ok((status, raw[header_end..header_end + content_length].to_vec()))
}

/// 从 `/json/list` 里挑 page target：优先非内部页（与源码 `pick_page_ws_url` 的意图一致）。
fn pick_page_ws_url(targets: &[Value]) -> Option<String> {
    let mut fallback: Option<String> = None;
    for target in targets {
        if target.get("type").and_then(Value::as_str) != Some("page") {
            continue;
        }
        let ws_url = target
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?;
        let page_url = target.get("url").and_then(Value::as_str).unwrap_or("");
        let is_internal = ["devtools://", "chrome://", "edge://", "chrome-extension://", "edge-extension://"]
            .iter()
            .any(|prefix| page_url.starts_with(prefix));
        if !is_internal {
            return Some(ws_url.to_string());
        }
        if fallback.is_none() {
            fallback = Some(ws_url.to_string());
        }
    }
    fallback
}

/* ------------------------------------------------------------ 启动 */

/// 定位浏览器：先 Edge，再 Chrome。返回 (内核, 可执行文件路径)。
fn locate_browser() -> Option<(BrowserKernel, PathBuf)> {
    let edge = cdp::find_browser(BrowserKernel::Edge);
    let chrome = cdp::find_browser(BrowserKernel::Chrome);
    match (edge, chrome) {
        (Some(exe), _) => Some((BrowserKernel::Edge, exe)),
        (None, Some(exe)) => Some((BrowserKernel::Chrome, exe)),
        (None, None) => None,
    }
}

/// 只启动浏览器（分配端口 + 进程），带竞态重试：`free_port()` 返回的端口可能在浏览器
/// 绑定前被别的程序占用，表现为进程提前退出。进程起来了就返回。
fn launch_with_retry(exe: &Path, tag: &str) -> BrowserProcess {
    let mut last_err = String::new();
    for attempt in 1..=MAX_START_ATTEMPTS {
        let port = cdp::free_port().unwrap_or_else(|| panic!("free_port() 未能分配到空闲端口"));
        match BrowserProcess::launch(exe, port, tag) {
            Ok(proc) => return proc,
            Err(e) => {
                eprintln!("[启动] 第 {attempt}/{MAX_START_ATTEMPTS} 次启动失败：{e}");
                last_err = e;
            }
        }
    }
    panic!("连续 {MAX_START_ATTEMPTS} 次都无法启动浏览器，最后一次错误：{last_err}");
}

/// 全链路测试用的启动：每次尝试先走公开 API `wait_for_page_target`；失败时改用回退探测
/// （浏览器进程保留，不重复启动）。回退也拿不到地址才算这次尝试失败。
/// 返回 (进程, 客户端, 是否走了回退, 公开 API 的最后一次错误)。
fn start_and_connect(
    exe: &Path,
    kernel: BrowserKernel,
) -> (BrowserProcess, CdpClient, bool, Option<String>) {
    let mut public_api_errors: Vec<String> = Vec::new();
    for attempt in 1..=MAX_START_ATTEMPTS {
        let mut proc = launch_with_retry(exe, "e2e");
        let port = proc.port;
        match ws_url_via_public_api(port) {
            Ok(ws_url) => {
                let client = connect_or_panic(&ws_url, port);
                if attempt > 1 {
                    println!("[启动] 第 {attempt} 次尝试成功（此前失败：{public_api_errors:?}）");
                }
                return (proc, client, false, None);
            }
            Err(public_err) => {
                public_api_errors.push(public_err.clone());
                let exited = proc.has_exited();
                match if exited { Err("浏览器进程已提前退出".to_string()) } else { ws_url_via_content_length_fallback(port) } {
                    Ok(ws_url) => {
                        let client = connect_or_panic(&ws_url, port);
                        return (proc, client, true, Some(public_err));
                    }
                    Err(fallback_err) => {
                        eprintln!(
                            "[启动] 第 {attempt}/{MAX_START_ATTEMPTS} 次尝试失败。公开 API：{public_err}；回退探测：{fallback_err}"
                        );
                        // 这次尝试作废：进程交给守卫回收，换端口重来。
                    }
                }
            }
        }
    }
    panic!(
        "步骤 2/3：连续 {MAX_START_ATTEMPTS} 次都无法拿到页面调试地址并连上。公开 API wait_for_page_target 的错误：{public_api_errors:?}"
    );
}

fn connect_or_panic(ws_url: &str, port: u16) -> CdpClient {
    CdpClient::connect(ws_url).unwrap_or_else(|e| panic!("步骤 3：CdpClient::connect 失败（端口 {port}）：{e}"))
}

/* ------------------------------------------------------------ 页面 */

/// 轮询到 `readyState == "complete"` 且 `#go` 已存在。
fn wait_page_ready(client: &mut CdpClient) -> Result<(), String> {
    let deadline = Instant::now() + PAGE_READY_TIMEOUT;
    let mut last_error = String::new();
    loop {
        match client.evaluate(
            "document.readyState === 'complete' && !!document.getElementById('go')",
            false,
        ) {
            Ok(Value::Bool(true)) => return Ok(()),
            Ok(_) => {}
            // 导航进行中 execution context 可能被销毁，属于瞬时错误；到超时再报。
            Err(e) => last_error = e,
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "等待测试页就绪超时（{} 毫秒），最后一次求值结果：{last_error}",
                PAGE_READY_TIMEOUT.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 导航到 data: 测试页；`Page.navigate` 对 data: 失败时，退回用 `Runtime.evaluate`
/// 直接把 HTML 写进当前文档。返回实际采用的方式。
fn open_test_page(client: &mut CdpClient) -> Result<&'static str, String> {
    let url = data_url(PAGE_HTML);
    match client.navigate(&url) {
        Ok(()) if wait_page_ready(client).is_ok() => return Ok("Page.navigate → data: URL"),
        Ok(()) => eprintln!("[页面] navigate 到 data: URL 后页面未就绪，改用 Runtime.evaluate 写入"),
        Err(e) => eprintln!("[页面] navigate 到 data: URL 失败，改用 Runtime.evaluate 写入：{e}"),
    }
    let injected = serde_json::to_string(PAGE_HTML).map_err(|e| e.to_string())?;
    client.evaluate(
        &format!("document.open(); document.write({injected}); document.close(); true"),
        false,
    )?;
    wait_page_ready(client)?;
    Ok("Runtime.evaluate → document.write")
}

fn report_version(client: &mut CdpClient) -> String {
    let version = client.call("Browser.getVersion", json!({})).ok();
    let field = |name: &str| {
        version
            .as_ref()
            .and_then(|v| v.get(name))
            .and_then(Value::as_str)
            .unwrap_or("未知")
            .to_string()
    };
    let product = field("product");
    println!(
        "[版本] 浏览器 {}，CDP 协议版本 {}",
        product,
        field("protocol-Version")
    );
    product
}

fn finish(mut proc: BrowserProcess, client: &mut CdpClient) {
    // 先让浏览器自己退出，再由守卫确认进程结束并删除临时目录。
    let _ = client.call("Browser.close", json!({}));
    let exited_by_itself = proc.wait_exit(GRACEFUL_EXIT_TIMEOUT);
    proc.cleanup()
        .unwrap_or_else(|e| panic!("收尾：结束浏览器进程 / 删除临时目录失败：{e}"));
    println!(
        "[收尾] ✓ 浏览器进程已{}，临时 profile 目录已删除",
        if exited_by_itself { "自行退出" } else { "被强制结束" }
    );
}

/* ------------------------------------------------------------ 测试 1：严格钉住公开 API */

/// 任务步骤 1–3：定位浏览器 → 自己启动 → `wait_for_page_target` 拿到 websocket 地址 →
/// `CdpClient::connect`。这里**不做任何回退**：公开 API 在真实浏览器上不可用时必须红。
#[test]
fn wait_for_page_target_finds_real_browser_page() {
    let Some((kernel, exe)) = locate_browser() else {
        println!("SKIP：本机未找到 Edge 或 Chrome，CDP 真机冒烟测试跳过（不计失败）。");
        return;
    };
    println!("[步骤 1] ✓ 定位到浏览器：{}（{}）", kernel.label(), exe.display());

    let mut last_error = String::new();
    for attempt in 1..=MAX_START_ATTEMPTS {
        let mut proc = launch_with_retry(&exe, "wait-target");
        println!("[步骤 2] ✓ 已以 --headless=new 启动 {}（独立临时 profile）", kernel.label());
        let port = proc.port;
        let started = Instant::now();
        match ws_url_via_public_api(port) {
            Ok(ws_url) => {
                println!(
                    "[步骤 3] ✓ wait_for_page_target 在 {} 毫秒内返回 websocket 地址：{ws_url}",
                    started.elapsed().as_millis()
                );
                let mut client = connect_or_panic(&ws_url, port);
                report_version(&mut client);
                finish(proc, &mut client);
                return;
            }
            Err(e) => {
                let exited = proc.has_exited();
                last_error = format!("{e}{}", if exited { "（浏览器进程已提前退出）" } else { "" });
                eprintln!("[步骤 3] ✗ 第 {attempt}/{MAX_START_ATTEMPTS} 次：{last_error}");
                proc.cleanup().unwrap_or_else(|err| panic!("收尾失败：{err}"));
            }
        }
    }
    panic!(
        "步骤 3：公开 API wait_for_page_target 连续 {MAX_START_ATTEMPTS} 次都没能在真实 {} 上拿到页面调试地址。最后一次错误：{last_error}\n\
         排查提示：错误前缀是「读取…的响应失败」说明 TCP 已连上、是读响应超时 —— \
         请检查 src/services/cdp.rs 的 http_get_json_list 是否仍在用 read_to_end 等连接关闭 \
         （DevTools 的 HTTP 服务响应后不关闭连接，应按 Content-Length 读取）。",
        kernel.label()
    );
}

/* ------------------------------------------------------------ 测试 2：全链路冒烟 */

#[test]
fn cdp_drives_headless_system_browser_end_to_end() {
    let Some((kernel, exe)) = locate_browser() else {
        println!("SKIP：本机未找到 Edge 或 Chrome，CDP 真机冒烟测试跳过（不计失败）。");
        return;
    };
    println!("[步骤 1] ✓ 定位到浏览器：{}（{}）", kernel.label(), exe.display());

    let (mut proc, mut client, used_fallback, public_api_error) = start_and_connect(&exe, kernel);
    println!("[步骤 2] ✓ 已以 --headless=new 启动 {}（独立临时 profile）", kernel.label());
    if used_fallback {
        println!(
            "[步骤 3] ⚠ 公开 API wait_for_page_target 在真实浏览器上失败，本测试改用内置回退（按 Content-Length 读取 /json/list）\
             拿到 websocket 地址并连接成功；其余步骤照常在真机上验证。公开 API 错误原文：{}",
            public_api_error.unwrap_or_default()
        );
    } else {
        println!("[步骤 3] ✓ wait_for_page_target 拿到 websocket 地址并 CdpClient::connect 成功");
    }
    report_version(&mut client);

    // 步骤 4：导航到 data: 测试页。
    let how = open_test_page(&mut client).unwrap_or_else(|e| panic!("步骤 4：打开测试页失败：{e}"));
    let href = client.page_url().unwrap_or_default();
    println!(
        "[步骤 4] ✓ 测试页已打开（{how}），当前地址前缀「{}…」",
        href.chars().take(24).collect::<String>()
    );
    assert!(
        href.starts_with("data:text/html") || how.starts_with("Runtime.evaluate"),
        "步骤 4：当前页面应是 data: 测试页，实际地址 {href:?}"
    );

    // 步骤 5：evaluate / focus + insert_text / 回读。
    let four = client
        .evaluate("2 + 2", false)
        .expect("步骤 5：evaluate('2 + 2') 不应报错");
    assert_eq!(four, json!(4), "步骤 5：evaluate('2 + 2') 应返回 4，实际 {four}");
    println!("[步骤 5a] ✓ evaluate('2 + 2') 返回 4");

    for (selector, text) in [("#a", "12"), ("#b", "8")] {
        let focused = client
            .evaluate(
                &format!(
                    "(() => {{ const el = document.querySelector('{selector}'); el.focus(); return document.activeElement === el; }})()"
                ),
                false,
            )
            .unwrap_or_else(|e| panic!("步骤 5：聚焦 {selector} 时 evaluate 报错：{e}"));
        assert_eq!(focused, json!(true), "步骤 5：调用 focus 后 {selector} 应成为 activeElement");
        client
            .insert_text(text)
            .unwrap_or_else(|e| panic!("步骤 5：对 {selector} 调用 insert_text({text:?}) 失败：{e}"));
        let read_back = client
            .evaluate(&format!("document.querySelector('{selector}').value"), false)
            .unwrap_or_else(|e| panic!("步骤 5：回读 {selector}.value 失败：{e}"));
        assert_eq!(
            read_back,
            json!(text),
            "步骤 5：insert_text 后 {selector}.value 应为 {text:?}（受控输入框填分的核心步骤），实际 {read_back}"
        );
        println!("[步骤 5b] ✓ 聚焦 {selector} → insert_text({text:?}) → 回读 value = {read_back}");
    }

    // 步骤 6：取 #go 中心坐标并点击，标题应变为 done。
    let center = client
        .evaluate(
            "(() => { const r = document.getElementById('go').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()",
            false,
        )
        .expect("步骤 6：读取 #go 的中心坐标不应报错");
    let x = center["x"].as_f64().unwrap_or_else(|| panic!("步骤 6：#go 中心 x 不是数字：{center}"));
    let y = center["y"].as_f64().unwrap_or_else(|| panic!("步骤 6：#go 中心 y 不是数字：{center}"));
    assert!(x >= 0.0 && y >= 0.0, "步骤 6：#go 中心坐标应为非负视口坐标，实际 ({x}, {y})");
    client
        .click(x, y)
        .unwrap_or_else(|e| panic!("步骤 6：click({x}, {y}) 失败：{e}"));
    let title = client
        .evaluate("document.title", false)
        .expect("步骤 6：回读 document.title 不应报错");
    assert_eq!(
        title,
        json!("done"),
        "步骤 6：点击 #go 后 document.title 应为 \"done\"，实际 {title}"
    );
    println!("[步骤 6] ✓ #go 中心 ({x}, {y}) → click → document.title = {title}");

    // 步骤 7：截图非空且解码后是 PNG。
    let png_b64 = client
        .screenshot_base64()
        .expect("步骤 7：screenshot_base64 不应报错");
    assert!(!png_b64.is_empty(), "步骤 7：截图 base64 不应为空");
    let decoded = decode_base64(&png_b64).unwrap_or_else(|e| panic!("步骤 7：截图 base64 解码失败：{e}"));
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    assert!(
        decoded.starts_with(&PNG_SIGNATURE),
        "步骤 7：截图解码后应以 PNG 文件头 89 50 4E 47 0D 0A 1A 0A 开头，实际前 8 字节 {:02X?}",
        &decoded.iter().take(8).collect::<Vec<_>>()
    );
    println!(
        "[步骤 7] ✓ 截图 base64 长度 {}，解码后 {} 字节，PNG 文件头正确",
        png_b64.len(),
        decoded.len()
    );

    // 步骤 8：故意抛异常的表达式必须返回 Err，且错误信息带原始异常文本。
    match client.evaluate("throw new Error('boom')", false) {
        Err(message) => {
            assert!(
                message.contains("页面脚本执行异常") && message.contains("boom"),
                "步骤 8：异常表达式的错误信息应说明页面脚本异常并含 boom，实际 {message:?}"
            );
            println!("[步骤 8] ✓ throw new Error('boom') 返回 Err：{message}");
        }
        Ok(v) => panic!("步骤 8：throw new Error('boom') 应返回 Err，实际返回 Ok({v})"),
    }

    finish(proc, &mut client);
}
