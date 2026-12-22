//! 真实浏览器端到端测试：在无头 Edge/Chrome 里打开本地假阅卷平台，
//! 验证提交闸门实际用到的页面脚本（预检、失焦回读、按钮状态）与五道闸门、真实填分和提交。

use grading_exam::core::submit_guard::{GuardDenyReason, GuardProbe, GuardState, TransactionalSubmitGuard};
use grading_exam::model::BrowserKernel;
use grading_exam::services::browser::{blur_readback_js, button_state_js, probe_point_js};
use grading_exam::services::cdp::{self, CdpClient};
use grading_exam::ui::panels::browser::content_token;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Proc {
    child: Child,
    profile: PathBuf,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match std::fs::remove_dir_all(&self.profile) {
                Ok(_) => break,
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break,
            }
        }
    }
}

fn launch_headless(exe: &PathBuf, tag: &str) -> (Proc, u16) {
    for _ in 0..3 {
        let port = cdp::free_port().expect("free_port");
        let profile = std::env::temp_dir().join(format!("ge-browser-e2e-{tag}-{}-{port}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        let child = Command::new(exe)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-default-browser-check",
                &format!("--remote-debugging-port={port}"),
                &format!("--user-data-dir={}", profile.display()),
                "about:blank",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("启动浏览器");
        let proc = Proc { child, profile };
        if cdp::wait_for_page_target(port, Duration::from_secs(15)).is_ok() {
            return (proc, port);
        }
        // 竞态：端口被占导致浏览器没起来，重试
    }
    panic!("连续三次都无法启动带调试端口的无头浏览器");
}

fn wait_js(client: &mut CdpClient, expr: &str, timeout: Duration) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    loop {
        match client.evaluate(expr, false) {
            Ok(Value::Bool(true)) => return client.evaluate(expr, false),
            Ok(v) => {
                if !matches!(v, Value::Bool(false)) {
                    return Ok(v);
                }
            }
            Err(e) => last = e,
        }
        if Instant::now() >= deadline {
            return Err(format!("等待条件超时：{expr}（最后一次错误：{last}）"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn guard_scripts_drive_a_real_browser_through_fill_and_submit() {
    let (kernel, exe) = match (cdp::find_browser(BrowserKernel::Edge), cdp::find_browser(BrowserKernel::Chrome)) {
        (Some(e), _) => (BrowserKernel::Edge, e),
        (None, Some(c)) => (BrowserKernel::Chrome, c),
        (None, None) => {
            println!("SKIP：本机既没有 Edge 也没有 Chrome");
            return;
        }
    };
    let (proc, port) = launch_headless(&exe, "guard");
    let ws = cdp::wait_for_page_target(port, Duration::from_secs(20)).expect("拿到页面调试地址");
    let mut client = CdpClient::connect(&ws).expect("连接 CDP");
    println!("[浏览器] {:?}，端口 {port}", kernel);

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-platform.html");
    let url = url::Url::from_file_path(&fixture).expect("file url").to_string();
    client.navigate(&url).expect("打开假阅卷平台");
    wait_js(&mut client, "(document.readyState === 'complete' && !!document.querySelector('input[name=\"score\"]'))", Duration::from_secs(10))
        .expect("页面就绪");
    println!("[页面] 已打开本地假阅卷平台");

    let pts = client
        .evaluate(
            "(() => { const i = document.querySelector('input[name=\"score\"]').getBoundingClientRect(); \
             const b = document.getElementById('submit-btn').getBoundingClientRect(); \
             const q = document.querySelector('.question-image').getBoundingClientRect(); \
             return { ix: i.left + i.width/2, iy: i.top + i.height/2, bx: b.left + b.width/2, by: b.top + b.height/2, \
             qx: q.left, qy: q.top, qw: q.width, qh: q.height }; })()",
            false,
        )
        .expect("取元素坐标");
    let f = |k: &str| pts.get(k).and_then(Value::as_f64).expect(k);
    let (ix, iy, bx, by) = (f("ix"), f("iy"), f("bx"), f("by"));

    // ── 预检脚本：输入框 / 提交按钮 / 图片
    let p_input = client.evaluate(&probe_point_js(Some("input[name=\"score\"]"), ix, iy, Some("#submit-btn"), bx, by), false).expect("probe input");
    assert_eq!(p_input["tag"], "input");
    assert_eq!(p_input["isSubmit"], false);
    let p_submit = client.evaluate(&probe_point_js(Some("#submit-btn"), bx, by, Some("#submit-btn"), bx, by), false).expect("probe submit");
    assert_eq!(p_submit["tag"], "button");
    assert_eq!(p_submit["isSubmit"], true, "命中的是提交按钮，必须能识别出来");
    let p_img = client.evaluate(&probe_point_js(None, f("qx") + f("qw") / 2.0, f("qy") + f("qh") / 2.0, Some("#submit-btn"), bx, by), false).expect("probe img");
    assert_eq!(p_img["tag"], "img");
    assert_eq!(p_img["isSubmit"], false);
    println!("[预检] ✓ 命中输入框 / 提交按钮 / 图片 三种情况识别正确");

    // ── 卷面指纹：同一区域两次截图令牌相同
    let clip = json!({"x": f("qx"), "y": f("qy"), "width": f("qw"), "height": f("qh"), "scale": 1});
    let shot1 = client.call("Page.captureScreenshot", json!({"format": "png", "clip": clip})).expect("截图1");
    let shot2 = client.call("Page.captureScreenshot", json!({"format": "png", "clip": clip})).expect("截图2");
    let b1 = shot1["data"].as_str().unwrap();
    let b2 = shot2["data"].as_str().unwrap();
    let token = content_token(b1);
    assert!(!token.is_empty());
    assert_eq!(token, content_token(b2), "同一卷面重复截图应得到相同令牌");
    println!("[卷面指纹] ✓ {token}");

    // ── 闸门：上锁 → 预检放行/拦截 → 填分 → 失焦回读 → 提交授权
    let mut guard = TransactionalSubmitGuard::new();
    assert!(guard.arm_paper(&token).ok, "新卷应能上锁");
    let probe_ok = GuardProbe {
        live_paper_token: Some(token.clone()),
        hit_tag: Some("input".into()),
        hit_id: None,
        hit_is_submit_button: false,
        settled_input_value: None,
        submit_btn_disabled: false,
    };
    assert!(guard.can_click_score_input(&probe_ok).ok, "命中输入框应放行");
    let mut probe_bad = probe_ok.clone();
    probe_bad.hit_is_submit_button = true;
    assert_eq!(guard.can_click_score_input(&probe_bad).reason, Some(GuardDenyReason::MisclickWouldHitSubmit), "命中提交按钮必须拦截");

    // 真实填分：聚焦 → insertText → 立即回读
    let focus = client.evaluate("(() => { const el = document.querySelector('input[name=\"score\"]'); el.focus(); return document.activeElement === el; })()", false).unwrap();
    assert_eq!(focus, Value::Bool(true));
    client.insert_text("8").expect("insertText");
    let immediate = client.evaluate("document.querySelector('input[name=\"score\"]').value", false).unwrap();
    assert_eq!(immediate, Value::String("8".into()));
    // 失焦回读脚本
    let rb = client.evaluate(&blur_readback_js(Some("input[name=\"score\"]"), ix, iy), false).expect("失焦回读");
    assert_eq!(rb["found"], true);
    assert_eq!(rb["value"], "8", "失焦后按选择器读回应为 8");
    let state_after_fill = client.evaluate("document.getElementById('state-score').value", false).unwrap();
    assert_eq!(state_after_fill, Value::String("8".into()), "受控组件内部状态应被更新");
    println!("[填分] ✓ insertText 生效，失焦回读一致");

    // 提交按钮状态脚本
    let bs = client.evaluate(&button_state_js(Some("#submit-btn"), bx, by), false).expect("按钮状态");
    assert_eq!(bs["found"], true);
    assert_eq!(bs["disabled"], false, "未禁用");
    assert_eq!({ let js = format!("(() => {{ const b = document.getElementById('submit-btn'); b.disabled = true; const r = {}; b.disabled = false; return r.disabled; }})()", button_state_js(Some("#submit-btn"), bx, by)); client.evaluate(&js, false).unwrap() }, Value::Bool(true), "禁用态应识别为 disabled");

    // 提交授权（闸门3+4）：回读一致才写账本
    let mut submit_probe = GuardProbe {
        live_paper_token: Some(token.clone()),
        submit_btn_disabled: false,
        settled_input_value: Some(rb["value"].as_str().unwrap().to_string()),
        ..Default::default()
    };
    let bad = TransactionalSubmitGuard::authorize_submit_click(&mut guard, "8", &GuardProbe { settled_input_value: Some("7".into()), ..submit_probe.clone() });
    assert!(!bad.ok, "回读值与期望不一致不得提交");
    let ok = guard.authorize_submit_click("8", &submit_probe);
    assert!(ok.ok, "回读一致应放行：{:?}", ok);
    assert_eq!(guard.state(), GuardState::SubmitDispatched);
    assert_eq!(guard.take_persist(), vec![token.clone()], "点提交前先拿到待落盘令牌");
    submit_probe.live_paper_token = Some("other".into());

    // 真实点击提交
    client.click(bx, by).expect("点击提交");
    wait_js(&mut client, "document.getElementById('status').textContent.indexOf('已提交') === 0", Duration::from_secs(5)).expect("平台显示已提交");
    let status = client.evaluate("document.getElementById('status').textContent", false).unwrap();
    assert_eq!(status, Value::String("已提交：8".into()), "平台收到的是填进去的分数");
    let log = client.evaluate("window.__fakePlatform ? JSON.stringify(window.__fakePlatform.log.map(e => e.op + ':' + (e.op === 'fill' ? e.value : e.score))) : ''", false).unwrap();
    let log = log.as_str().unwrap_or("");
    println!("[提交] 平台状态={status}，操作记录={log}");
    assert!(log.contains("fill:8") && log.contains("submit:8") && log.find("fill:8") < log.find("submit:8"), "必须按真实填分→提交的顺序发生：{log}");

    // 换卷确认（闸门5）
    let mut wal: BTreeSet<String> = [token.clone()].into_iter().collect();
    assert_eq!(guard.settle_after_submit(Some(&token)), GuardState::UnknownHalt, "页面没换卷即结果不明，必须停机");
    assert_eq!(guard.arm_paper("new-token").reason, Some(GuardDenyReason::GuardHaltedPreviousSubmitUnknown), "停机后不得再给任何卷上锁");
    let mut guard2 = TransactionalSubmitGuard::new();
    assert!(guard2.arm_paper(&token).ok);
    assert!(guard2.authorize_submit_click("8", &GuardProbe { live_paper_token: Some(token.clone()), settled_input_value: Some("8".into()), ..Default::default() }).ok);
    assert_eq!(guard2.settle_after_submit(Some("next-token")), GuardState::ConfirmedNext);
    assert!(TransactionalSubmitGuard::check_next_paper_stable(Some("next-token"), Some("next-token"), &wal).ok);
    assert_eq!(TransactionalSubmitGuard::check_next_paper_stable(Some(&token), Some(&token), &wal).reason, Some(GuardDenyReason::NextPaperAlreadySubmitted));
    wal.insert("next-token".into());
    let _ = guard2.release_halt(None);

    let _ = client.call("Browser.close", json!({}));
    drop(client);
    drop(proc);
    println!("[收尾] 浏览器已关闭，临时配置目录已清理");
}
