//! 全流程集成测试（真实无头浏览器 + 本地模拟 AI 服务 + 真实的应用状态机）：
//! 打开假阅卷平台 → 给卷面上锁 → AI 评分 → 核对卷面 → 预检 → 填分 → 失焦回读 →
//! 提交前核对 → 查按钮状态 → 先记账 → 点击提交 → 等待换卷（页面未换 → 结果不明停机）→
//! 人工放行 → 同一卷面再次尝试被账本拒绝。
//!
//! 需要本机有 Edge 或 Chrome；没有则跳过。测试通过环境变量让浏览器以无头模式启动。

use serde_json::json;
use starpaper::core::submit_guard::GuardState;
use starpaper::model::*;
use starpaper::services::browser::BrowserCommand;
use starpaper::services::cdp;
use starpaper::services::store::StoreSource;
use starpaper::ui::GradingApp;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("starpaper-flow-{tag}-{}-{}", std::process::id(), now_ms()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 本地 OpenAI 兼容服务：无论请求内容如何，都返回一个合法的评分 JSON。
fn mock_ai() -> AIConfig {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                let mut raw = Vec::new();
                let mut need = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut buf) else { break };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if need == 0 {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                            need = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if raw.len() >= pos + 4 + need {
                                break;
                            }
                        }
                    } else if raw.len() >= need + 1024 {
                        break;
                    }
                }
                let content = r#"{"score":5,"confidence":0.9,"comment":"步骤完整","hitPoints":["要点"],"missedPoints":[]}"#;
                let body = json!({
                    "choices": [{"message": {"role": "assistant", "content": content}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    AIConfig {
        provider: ProviderId::Custom,
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: "test".into(),
        model: "deepseek-flash".into(),
        disable_thinking: true,
        max_tokens: 8000,
        temperature: 0.1,
        timeout_ms: 10_000,
    }
}

fn wait_until(app: &mut GradingApp, what: &str, timeout: Duration, mut done: impl FnMut(&GradingApp) -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        starpaper::ui::panels::browser::poll(app);
        if done(app) {
            return;
        }
        if Instant::now() >= deadline {
            let logs: Vec<String> = app.logs.iter().rev().take(12).map(|l| l.message.clone()).collect();
            panic!("等待「{what}」超时。最近日志：\n{}", logs.join("\n"));
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

#[test]
fn full_browser_flow_runs_all_five_gates_and_never_resubmits() {
    let Some((mut app, dir)) = setup("auto", None) else { return };
    // 开始连续阅卷（自动模式）
    starpaper::ui::panels::browser::start_cycle(&mut app, true);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        starpaper::ui::panels::browser::poll(&mut app);
        if app.browser.guard.is_halted() {
            break;
        }
        // 任何一步失败都会让流程停下并写 last_error
        if app.browser.last_error.is_some() && !app.browser.loop_active {
            break;
        }
        if Instant::now() >= deadline {
            let logs: Vec<String> = app.logs.iter().rev().take(20).map(|l| l.message.clone()).collect();
            panic!("流程超时未结束。最近日志：\n{}", logs.join("\n"));
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let recent: Vec<String> = app.logs.iter().map(|l| l.message.clone()).collect();
    println!("── 流程日志 ──\n{}", recent.join("\n"));
    for line in ["已给当前卷上锁", "填分前预检通过", "填分立即回读一致", "失焦后回读一致", "已先写入账本落盘", "已点击提交按钮"]
    {
        assert!(recent.iter().any(|l| l.contains(line)), "日志里应出现「{line}」");
    }
    assert!(
        app.browser.last_error.as_deref().unwrap_or("").contains("提交结果不明"),
        "期望因无法确认换卷而停机，而不是其他错误：{:?}",
        app.browser.last_error
    );
    assert!(app.browser.guard.is_halted(), "点击提交后页面没有换卷，应停机等人工确认");
    assert!(app.db.guard_halted, "停机状态应写入配置文件");
    assert_eq!(app.db.submit_wal.len(), 1, "提交前应已把一个卷面指纹写入账本");
    let w0 = app.db.submit_wal[0].clone();
    let on_disk = std::fs::read_to_string(dir.join("starpaper.json")).unwrap();
    assert!(on_disk.contains(&w0) && on_disk.contains("\"guardHalted\": true"), "账本与停机标志应已落盘");

    // 停机状态下不允许再给任何卷上锁
    starpaper::ui::panels::browser::release_guard_halt(&mut app);
    assert_eq!(app.browser.guard.state(), GuardState::Idle);
    assert!(!app.db.guard_halted);

    // 人工放行后，同一张卷面（指纹仍在账本里）再次尝试，必须被拒绝，不能二次提交
    let before = app.logs.len();
    app.browser.last_error = None;
    starpaper::ui::panels::browser::start_cycle(&mut app, true);
    wait_until(&mut app, "账本拒绝重复卷面", Duration::from_secs(15), |a| {
        a.browser.last_error.is_some() && !a.browser.loop_active
    });
    let new_logs: Vec<String> = app.logs.iter().skip(before).map(|l| l.message.clone()).collect();
    assert!(new_logs.iter().any(|l| l.contains("已在已提交账本中")), "应明确拒绝已提交过的卷面：{new_logs:?}");
    assert_eq!(app.db.submit_wal.len(), 1, "不应产生新的账本记录");

    app.browser.handle.as_ref().unwrap().send(BrowserCommand::Close);
    let _ = std::thread::sleep(Duration::from_millis(800));
    starpaper::ui::panels::browser::poll(&mut app);
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

fn setup(tag: &str, custom_url: Option<String>) -> Option<(GradingApp, PathBuf)> {
    let (kernel, _exe) = match (cdp::find_browser(BrowserKernel::Edge), cdp::find_browser(BrowserKernel::Chrome)) {
        (Some(e), _) => (BrowserKernel::Edge, e),
        (None, Some(c)) => (BrowserKernel::Chrome, c),
        (None, None) => {
            println!("SKIP：本机既没有 Edge 也没有 Chrome");
            return None;
        }
    };
    std::env::set_var("STARPAPER_BROWSER_HEADLESS", "1");
    let dir = temp_dir(tag);
    let mut app = GradingApp::new_with(eframe::egui::Context::default(), dir.clone(), StoreSource::Explicit);
    app.db.settings.ai = mock_ai();
    app.browser.kernel = kernel;
    app.browser.mode = GradingMode::Top;
    app.browser.throttle_ms = 60; // 测试里把节流调小，缩短总时长
    app.browser.max_papers = 5;
    app.browser.next_timeout_ms = 1600;
    app.browser.question.stem = "Q12".into();
    app.browser.question.full_score = 5.0;
    app.browser.question.scoring_points = vec!["要点".into()];
    app.browser.question.reference_answer = "略".into();

    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-platform.html");
    let url = custom_url.clone().unwrap_or_else(|| url::Url::from_file_path(&fixture).expect("file url").to_string());
    app.browser.handle.as_ref().unwrap().send(BrowserCommand::Open { url, kernel });
    wait_until(&mut app, "浏览器打开", Duration::from_secs(25), |a| a.browser.open);

    // 假平台上三个元素的坐标（页面 1280 宽、元素位置固定；见 fixture 的样式）
    let mut picks: HashMap<PickKind, PickResult> = HashMap::new();
    picks.insert(
        PickKind::QuestionRegion,
        PickResult {
            kind: PickKind::QuestionRegion,
            mode: PickMode::Element,
            top_x: 232.0,
            top_y: 157.0,
            width: 400.0,
            height: 200.0,
            selector: Some(".question-image".into()),
            tag: Some("img".into()),
            ..Default::default()
        },
    );
    picks.insert(
        PickKind::ScoreInput,
        PickResult {
            kind: PickKind::ScoreInput,
            mode: PickMode::Element,
            top_x: 96.0,
            top_y: 283.0,
            width: 120.0,
            height: 32.0,
            selector: Some("input[name=\"score\"]".into()),
            tag: Some("input".into()),
            ..Default::default()
        },
    );
    picks.insert(
        PickKind::SubmitButton,
        PickResult {
            kind: PickKind::SubmitButton,
            mode: PickMode::Element,
            top_x: 184.0,
            top_y: 283.0,
            width: 60.0,
            height: 32.0,
            selector: Some("#submit-btn".into()),
            tag: Some("button".into()),
            ..Default::default()
        },
    );
    if custom_url.is_some() {
        for p in picks.values_mut() {
            p.mode = PickMode::Coordinate;
            p.selector = None;
            match p.kind {
                PickKind::ScoreInput => {
                    p.top_x = 120.;
                    p.top_y = 304.;
                }
                PickKind::SubmitButton => {
                    p.top_x = 234.;
                    p.top_y = 304.;
                }
                PickKind::QuestionRegion => {
                    p.top_x = 232.;
                    p.top_y = 172.;
                }
            }
        }
    }
    app.browser.snapshot.picks.clear();
    app.browser.handle.as_ref().unwrap().send(BrowserCommand::SetPicks { picks });
    wait_until(&mut app, "拾取配置同步", Duration::from_secs(5), |a| a.browser.snapshot.picks.len() == 3);
    wait_until(&mut app, "页面加载完成", Duration::from_secs(10), |a| !a.browser.snapshot.url.is_empty());
    std::thread::sleep(Duration::from_millis(900));

    Some((app, dir))
}

fn close(app: GradingApp, dir: PathBuf) {
    app.browser.handle.as_ref().unwrap().send(BrowserCommand::Close);
    drop(app);
    std::thread::sleep(Duration::from_millis(600));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn trial_standard_manual_and_steady_with_failed_ledger() {
    use starpaper::ui::panels::browser::*;
    let Some((mut app, dir)) = setup("modes", None) else { return };
    app.browser.mode = GradingMode::Trial;
    let resize = |app: &mut GradingApp, width: f64| {
        app.browser.handle.as_ref().unwrap().send(BrowserCommand::Coordinate {
            kind: PickKind::QuestionRegion,
            x: 232.,
            y: 157.,
            w: width,
            h: 200.,
        });
        wait_until(app, "同步题区", Duration::from_secs(5), |a| {
            a.browser.snapshot.picks[&PickKind::QuestionRegion].width == width
        });
    };
    resize(&mut app, 90.);
    start_cycle(&mut app, true);
    wait_until(&mut app, "小图拦截", Duration::from_secs(8), |a| {
        a.browser.last_error.as_deref().is_some_and(|e| e.contains("拒绝填分"))
    });
    assert!(app.browser.guard_settled.is_none() && app.db.usage_totals.total == 0);
    resize(&mut app, 400.);
    app.browser.last_ai = None;
    app.browser.mode = GradingMode::Standard;
    start_cycle(&mut app, true);
    wait_until(&mut app, "仅评分", Duration::from_secs(15), |a| a.browser.stage == Stage::Idle && a.browser.last_ai.is_some());
    assert!(app.browser.last_readback.is_none());
    assert!(app.db.submit_wal.is_empty());
    app.browser.mode = GradingMode::Trial;
    start_cycle(&mut app, true);
    wait_until(&mut app, "试运行", Duration::from_secs(15), |a| {
        a.browser.stage == Stage::Idle && a.browser.guard_settled.is_some()
    });
    assert!(app.db.submit_wal.is_empty());
    app.browser.score_input_text = "NaN".into();
    assert!(start_manual_fill(&mut app).is_err());
    app.browser.score_input_text = "3".into();
    start_manual_fill(&mut app).unwrap();
    wait_until(&mut app, "手动改为 3", Duration::from_secs(10), |a| a.browser.guard_settled.as_deref() == Some("3"));
    app.browser.mode = GradingMode::Steady;
    start_cycle(&mut app, true);
    wait_until(&mut app, "等待确认", Duration::from_secs(15), |a| a.browser.stage == Stage::AwaitingConfirm);
    assert!(app.db.submit_wal.is_empty());
    app.browser
        .handle
        .as_ref()
        .unwrap()
        .send(BrowserCommand::Eval { expr: "document.querySelector('input[name=score]').value='2'".into() });
    request_submit(&mut app);
    wait_until(&mut app, "拦截确认期间改分", Duration::from_secs(8), |a| {
        a.browser.last_error.as_deref().is_some_and(|s| s.contains("回读未通过"))
    });
    assert!(app.db.submit_wal.is_empty() && app.browser.guard_settled.is_none());
    start_cycle(&mut app, true);
    wait_until(&mut app, "再次等待确认", Duration::from_secs(10), |a| a.browser.stage == Stage::AwaitingConfirm);
    let bad = dir.join("not-a-directory");
    std::fs::write(&bad, "blocked").unwrap();
    app.data_dir = bad;
    request_submit(&mut app);
    wait_until(&mut app, "账本阻断", Duration::from_secs(8), |a| {
        a.browser.last_error.as_deref().is_some_and(|e| e.contains("账本写入失败"))
    });
    assert!(!app.browser.awaiting_submit);
    assert!(app.db.submit_wal.is_empty());
    assert!(!app.logs.iter().any(|l| l.message.contains("已点击提交按钮")));
    close(app, dir);
}

/// 两个源分别提供外页、内页；以平台实际收到的 POST 为证据。
#[test]
fn cross_origin_frame_coordinate_submit() {
    let (tx, rx) = std::sync::mpsc::channel();
    let serve = |html: &'static str| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let tx = tx.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(6)));
                    let mut stream = std::io::BufReader::new(stream);
                    let mut request = String::new();
                    if stream.read_line(&mut request).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut size = 0;
                    loop {
                        let mut line = String::new();
                        if stream.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(s) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            size = s.trim().parse::<usize>().unwrap();
                        }
                    }
                    let body = if request.starts_with("POST /api/submit ") {
                        let mut payload = vec![0; size];
                        stream.read_exact(&mut payload).unwrap();
                        tx.send(serde_json::from_slice::<serde_json::Value>(&payload).unwrap()).unwrap();
                        "{}"
                    } else {
                        html
                    };
                    let _=write!(stream.get_mut(),"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body);
                });
            }
        });
        port
    };
    let inner = serve(include_str!("fixtures/inner-frame.html"));
    let outer = serve(include_str!("fixtures/fake-platform-iframe.html"));
    let url = format!("http://127.0.0.1:{outer}/?framePort={inner}");
    let Some((mut app, dir)) = setup("iframe", Some(url)) else { return };
    starpaper::ui::panels::browser::start_cycle(&mut app, true);
    wait_until(&mut app, "跨源提交后未换卷停机", Duration::from_secs(18), |a| {
        a.browser.guard.is_halted() || a.browser.last_error.is_some()
    });
    assert!(app.browser.guard.is_halted(), "{:?}", app.browser.last_error);
    let body = rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(body["score"], "5");
    assert_eq!(body["log"].as_array().unwrap().last().unwrap()["op"], "submit");
    assert!(rx.try_recv().is_err());
    close(app, dir);
}
