//! 全流程集成测试：不依赖外网，把「设置 → AI 调用 → 阅卷任务 → 整卷报告 → 复核 → 学情 → 答题卡识别」
//! 各条链路用公开 API 串起来跑一遍。AI 调用走本文件自己起的本地 HTTP 服务。

use grading_exam::core::{analysis, exam, paper, paper_entry, review, sheet};
use grading_exam::model::*;
use grading_exam::services::{ai, export, store};
use serde_json::json;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("grading-exam-workflows-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/* ------------------------------------------------------------ 本地 AI 服务 */

/// 起一个按顺序返回预设内容的本地 OpenAI 兼容服务。每条预设是模型回复的正文。
fn mock_ai(responses: Vec<Result<String, u16>>) -> (AIConfig, Arc<Mutex<VecDeque<Result<String, u16>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let queue: Arc<Mutex<VecDeque<Result<String, u16>>>> = Arc::new(Mutex::new(VecDeque::from(responses)));
    let q = queue.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 65536];
            let mut raw = Vec::new();
            // 读完头部，再按 Content-Length 把请求体读够
            let mut body_len = 0usize;
            loop {
                let Ok(n) = stream.read(&mut buf) else { break };
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if body_len == 0 {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                        body_len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= pos + 4 + body_len {
                            break;
                        }
                    }
                } else if raw.len() >= body_len + 1024 {
                    break;
                }
            }
            let next = q.lock().unwrap().pop_front().unwrap_or(Ok("可用".into()));
            let (status, body) = match next {
                Ok(content) => (
                    "200 OK",
                    json!({ "choices": [{ "message": { "role": "assistant", "content": content } }],
                            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 } })
                    .to_string(),
                ),
                Err(code) => (match code { 500 => "500 Internal Server Error", _ => "400 Bad Request" }, "{\"error\":\"boom\"}".into()),
            };
            let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    let cfg = AIConfig {
        provider: ProviderId::Custom,
        base_url: format!("http://127.0.0.1:{port}/v1"),
        api_key: "test-key".into(),
        model: "deepseek-flash".into(),
        disable_thinking: true,
        max_tokens: 8000,
        temperature: 0.1,
        timeout_ms: 10_000,
    };
    (cfg, queue)
}

#[tokio::test]
async fn ai_calls_work_against_local_mock_and_report_http_errors() {
    let grade = r#"{"score":6,"comment":"步骤完整，单位缺失","hitPoints":["列方程"],"missedPoints":["单位"],"confidence":0.8}"#;
    let vision = r#"{"name":"张三","examNo":"001","answers":[{"index":1,"text":"A"},{"index":2,"text":"略"}]}"#;
    let parsed = r#"{"questions":[{"stem":"求摩尔质量","type":"calc","fullScore":10,"referenceAnswer":"100","scoringPoints":["列式","结果"]}]}"#;
    let (cfg, _q) = mock_ai(vec![
        Ok("可用".into()),
        Ok(grade.into()),
        Ok(grade.into()),
        Ok(grade.into()),
        Ok(grade.into()),
        Ok(vision.into()),
        Ok(parsed.into()),
        Err(500),
    ]);

    let ping = ai::test_connection(&cfg).await;
    assert!(ping.ok, "连接测试应成功：{}", ping.text);

    let question = AutoGradeQuestion {
        stem: "求碳酸钙的摩尔质量".into(),
        full_score: 10.0,
        reference_answer: "100 g/mol".into(),
        scoring_points: vec!["列式".into(), "结果".into()],
        subject: None,
    };
    let single = ai::grade_question(&cfg, &question, "M=40+12+48=100", &[]).await;
    let g = single.grade.as_ref().expect("单次评分应有结构化结果");
    assert!(single.ok && (0.0..=10.0).contains(&g.score), "得分应在 0..=满分");
    assert_eq!(g.hit_points, vec!["列方程".to_string()]);

    let multi = ai::grade_multi(&cfg, &question, "M=100", &[], 3).await;
    let ens = multi.grade.as_ref().and_then(|g| g.ensemble.as_ref()).expect("多次评分应带一致性汇总");
    assert_eq!(ens.runs, 3);

    let images = vec![ImagePart { data: "data:image/png;base64,AAAA".into(), mime: "image/png".into() }];
    let seen = ai::vision_answers(&cfg, &images, 2).await;
    let answers = seen.data.as_ref().and_then(|d| d.get("answers")).and_then(|a| a.as_array()).expect("应识别出作答");
    assert_eq!(answers.len(), 2);

    let paper = ai::parse_paper(&cfg, "一、求摩尔质量（10 分）", None).await;
    assert!(paper.ok && paper.data.is_some(), "解析试卷应返回结构化数据");

    let failed = ai::test_connection(&cfg).await;
    assert!(!failed.ok, "HTTP 500 应判为失败");
    assert!(failed.diag.raw_snippet.as_deref().unwrap_or("").contains("boom") || !failed.text.is_empty());
}

/* ------------------------------------------------------------ 设置与持久化 */

#[test]
fn settings_round_trip_and_corrupt_file_is_backed_up() {
    let dir = temp_dir("store");
    let (mut db, notices) = store::load_db(&dir);
    assert!(notices.is_empty());
    db.settings.general.theme = Theme::Dark;
    db.settings.general.theme_style = "violet".into();
    assert_eq!(db.settings.general.style_key(), "violet");
    db.settings.ai.base_url = "http://127.0.0.1:9/v1".into();
    db.settings.ai.model = "deepseek-flash".into();
    store::save_db(&db, &dir).expect("保存设置");
    let (back, notices) = store::load_db(&dir);
    assert!(notices.is_empty());
    assert_eq!(back.settings.general.theme, Theme::Dark);
    assert_eq!(back.settings.general.theme_style, "violet");
    assert_eq!(back.settings.ai.base_url, "http://127.0.0.1:9/v1");

    std::fs::write(store::db_file(&dir), "{not json").unwrap();
    let (fresh, notices) = store::load_db(&dir);
    assert_eq!(notices.len(), 1, "损坏文件必须给出提示");
    assert_eq!(fresh.settings.ai.base_url, AIConfig::default().base_url);
    let backups: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains(".corrupt-")).collect();
    assert_eq!(backups.len(), 1, "损坏的原文件应保留为备份");
    let _ = std::fs::remove_dir_all(&dir);
}

/* ------------------------------------------------------------ 阅卷任务 */

fn exam_def() -> ExamDefinition {
    let q = |id: &str, idx: i64, kind: QuestionType, full: f64, ans: Option<&str>, pts: Option<Vec<&str>>| ExamQuestion {
        question_id: id.into(),
        index: idx,
        kind,
        full_score: full,
        reference_answer: ans.map(Into::into),
        scoring_points: pts.map(|v| v.iter().map(|s| s.to_string()).collect()),
        ..Default::default()
    };
    ExamDefinition {
        id: "exam-1".into(),
        title: "期中测试".into(),
        subject: "数学".into(),
        full_score: 30.0,
        questions: vec![
            q("1", 1, QuestionType::Choice, 5.0, Some("B"), None),
            q("2", 2, QuestionType::Fill, 5.0, Some("42"), None),
            q("3", 3, QuestionType::Short, 10.0, None, Some(vec!["列方程", "求解"])),
            q("4", 4, QuestionType::Essay, 10.0, None, Some(vec!["论点", "论据"])),
        ],
        created_at: 1,
        updated_at: 1,
        source: None,
        note: None,
    }
}

#[test]
fn exam_task_flow_keeps_manual_scores_and_round_trips() {
    let dir = temp_dir("exam");
    let exam = exam_def();
    assert!(exam::validate_exam(&exam).errors.is_empty(), "试卷定义应合法：{:?}", exam::validate_exam(&exam).errors);

    let csv = "姓名,考号,1,2,3,4\n张三,001,B,42,列方程求解,论述完整\n李四,002,A,42,,\n王五,003,B,错误,略答,略答\n";
    let imported = exam::parse_answer_sheet_csv(csv, &exam, &exam::SheetImportOptions::default());
    assert!(imported.errors.is_empty(), "{:?}", imported.errors);
    assert_eq!(imported.sheets.len(), 3);

    let opts = exam::GradeSheetOptions::default();
    let zhang = exam::grade_exam_sheet(&imported.sheets[0], &exam, &opts);
    assert_eq!(zhang.result.details[0].score, 5.0, "选择题答对应得满分");
    assert_eq!(zhang.result.details[1].score, 5.0, "填空题答对应得满分");
    assert!(zhang.pending.contains(&"3".to_string()) && zhang.pending.contains(&"4".to_string()), "主观题应标记为待评");
    assert_eq!(zhang.result.details[2].pending, Some(true), "待评不是 0 分");
    let li = exam::grade_exam_sheet(&imported.sheets[1], &exam, &opts);
    assert_eq!(li.result.details[0].score, 0.0, "选择题答错得 0 分");

    // 人工给分：题 3 改 8 分，题 4 确认
    let changed = match exam::apply_manual_score(&zhang.result, &exam, "3", 8.0, &exam::ManualScoreOptions::default()) {
        exam::ManualOutcome::Ok { result, .. } => result,
        exam::ManualOutcome::Err { error } => panic!("人工改分失败：{error}"),
    };
    // 待评的题不能直接"确认"：没给过分就没有可确认的结论。
    match exam::confirm_detail(&changed, &exam, "4", &exam::ManualScoreOptions::default()) {
        exam::ManualOutcome::Err { error } => assert!(error.contains("尚未评分"), "应说明原因：{error}"),
        exam::ManualOutcome::Ok { .. } => panic!("未给分的题不应能被确认"),
    }
    let scored = match exam::apply_manual_score(&changed, &exam, "4", 6.0, &exam::ManualScoreOptions::default()) {
        exam::ManualOutcome::Ok { result, .. } => result,
        exam::ManualOutcome::Err { error } => panic!("人工给分失败：{error}"),
    };
    let confirmed = match exam::confirm_detail(&scored, &exam, "4", &exam::ManualScoreOptions::default()) {
        exam::ManualOutcome::Ok { result, .. } => result,
        exam::ManualOutcome::Err { error } => panic!("确认失败：{error}"),
    };
    assert_eq!(confirmed.details[2].score, 8.0);
    assert_eq!(confirmed.details[3].score, 6.0);
    assert_eq!(confirmed.details[2].adjustments.as_ref().map(Vec::len), Some(1));

    // 重新判分不能覆盖人工结论
    let regraded = exam::grade_exam_sheet(&imported.sheets[0], &exam, &exam::GradeSheetOptions { existing: Some(&confirmed), ..Default::default() });
    assert_eq!(regraded.result.details[2].score, 8.0, "人工改过的分在重算时应保持");
    assert_eq!(regraded.result.details[0].score, 5.0, "客观题照常重算");

    let results = vec![regraded.result, li.result, exam::grade_exam_sheet(&imported.sheets[2], &exam, &opts).result];
    let ranked = exam::rank_results(&results);
    assert_eq!(ranked.len(), 3);
    assert!(ranked[0].result.total >= ranked[1].result.total && ranked[1].result.total >= ranked[2].result.total, "排名应按总分降序");

    let archive = ExamArchive { version: 1, exam: exam.clone(), sheets: imported.sheets, results, updated_at: 7 };
    assert!(exam::validate_archive(&archive).is_empty(), "档案应合法");
    let summary = exam::to_exam_summary(&archive);
    assert_eq!(summary.sheet_count, 3);
    let mut db = PersistedDb::default();
    db.exams.insert(archive.exam.id.clone(), archive);
    store::save_db(&db, &dir).unwrap();
    let (back, _) = store::load_db(&dir);
    assert_eq!(back.exams["exam-1"].results.len(), 3, "档案往返后成绩数量一致");
    assert_eq!(back.exams["exam-1"].results[0].details[2].score, 8.0);
    let _ = std::fs::remove_dir_all(&dir);
}

/* ------------------------------------------------------------ 整卷报告与导出 */

fn sample_report() -> (Vec<StudentResult>, paper_entry::ParseOutcome) {
    let sheet_def = paper_entry::ScoreSheet::new(vec![
        QuestionMeta { question_id: "Q1".into(), kind: QuestionType::Choice, full_score: 5.0 },
        QuestionMeta { question_id: "Q2".into(), kind: QuestionType::Short, full_score: 10.0 },
    ]);
    let text = "姓名,考号,Q1,Q2\n张三,001,5,8\n李四,002,5,-\n王五,003,0,10\n";
    let parsed = paper_entry::parse_scores_text(text, &sheet_def);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    (paper_entry::build_results(&parsed.students, &sheet_def), parsed)
}

#[test]
fn paper_report_marks_missing_scores_and_exports() {
    let dir = temp_dir("paper");
    let (results, parsed) = sample_report();
    assert_eq!(parsed.warnings.len(), 1, "缺分应产生一条提醒");
    let missing = &results[1].details[1];
    assert!(missing.review_requested, "缺分的题应标记需复核");
    assert!(missing.comment.contains("未录入"), "评语应说明未录入");

    let meta = vec![
        QuestionMeta { question_id: "Q1".into(), kind: QuestionType::Choice, full_score: 5.0 },
        QuestionMeta { question_id: "Q2".into(), kind: QuestionType::Short, full_score: 10.0 },
    ];
    let report = paper::aggregate("paper-1", "单元测验", &results, Some(&meta));
    let st = &report.stats;
    assert_eq!(st.count, 3);
    // 张三 13/15、李四 5/15（缺的一题按 0 分参与汇总）、王五 10/15
    assert!((st.average.unwrap() - 9.333).abs() < 0.01, "平均分 {:?}", st.average);
    assert!((st.pass_rate.unwrap() - 2.0 / 3.0).abs() < 1e-3, "李四的得分率低于 60%，不应计入及格：{:?}", st.pass_rate);
    assert_eq!(st.distribution.iter().map(|b| b.count).sum::<usize>(), 3, "分箱人数之和应等于总人数");
    assert_eq!(st.by_type.iter().map(|t| t.count).sum::<usize>(), 6, "分层题次数应为 3 人 × 2 题");

    let xlsx = export::export_excel(&report, &dir.join("成绩.xlsx")).expect("导出 Excel");
    let md = export::export_markdown(&report, &dir.join("报告.md")).expect("导出 Markdown");
    let xbytes = std::fs::read(&xlsx).unwrap();
    assert!(xbytes.starts_with(b"PK"), "xlsx 应是合法的 zip");
    let mtext = std::fs::read_to_string(&md).unwrap();
    assert!(mtext.contains('#'), "Markdown 应有标题");
    assert!(mtext.contains("未录入") || mtext.contains("待"), "Markdown 应说明未录入的题");
    let _ = std::fs::remove_dir_all(&dir);
}

/* ------------------------------------------------------------ 复核队列 */

#[test]
fn review_queue_tracks_corrections_without_rewriting_the_original() {
    let low = GradeResult { score: 4.0, comment: "思路对但结论缺失".into(), confidence: 0.4, ..Default::default() };
    let high = GradeResult { score: 9.0, comment: "完整".into(), confidence: 0.95, review_requested: false, ..Default::default() };
    let opts = review::EnqueueOptions { paper_id: "p".into(), question_no: "3".into(), subject: "数学".into(), full_score: 10.0, ..Default::default() };
    let item = review::enqueue_if_needed(&low, &opts).expect("低置信度应入队");
    assert!(review::enqueue_if_needed(&high, &opts).is_none(), "高置信度且无告警不应入队");

    let mut queue = Vec::new();
    review::merge_into_queue(&mut queue, item);
    let none_yet = review::queue_stats(&queue);
    assert_eq!(none_yet.correction_rate, None, "没有人工结论时修正率应为空，而不是 0");

    let input = review::CorrectionInput { score: Some(7.0), ..Default::default() };
    let outcome = review::apply_manual_correction(&mut queue[0], &input);
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(queue[0].original.score, 4.0, "模型原始分不可变");
    assert_eq!(queue[0].effective.score, 7.0);
    assert_eq!(queue[0].history.len(), 1);
    assert_eq!(queue[0].status, ReviewStatus::Corrected);

    let stats = review::queue_stats(&queue);
    let rate = stats.correction_rate.expect("有人工结论后应有修正率");
    assert!((0.0..=1.0).contains(&rate));

    let pending = review::enqueue_if_needed(&low, &review::EnqueueOptions { question_no: "5".into(), ..opts.clone() }).unwrap();
    queue.push(pending);
    let sorted = review::sort_queue(&queue);
    assert_eq!(sorted[0].status, ReviewStatus::Pending, "待复核应排在前面");
}

#[test]
fn teaching_advice_always_carries_evidence() {
    let (results, _) = sample_report();
    let report = paper::aggregate("paper-1", "单元测验", &results, None);
    let advice = analysis::build_teaching_advice(&report.stats);
    for a in &advice {
        assert!(!a.evidence.trim().is_empty(), "建议必须带数据依据：{}", a.title);
    }
    assert!(!analysis::advice_summary(&report.stats).is_empty());
    let _ = analysis::describe_stats_problems(&report.stats);
}

/* ------------------------------------------------------------ 答题卡本地识别 */

#[test]
fn answer_sheet_omr_recognises_the_filled_bubble_and_refuses_without_key() {
    // 4 个选项各占 40 列，第 2 个选项涂黑。
    let mut matrix = vec![vec![255u8; 160]; 40];
    for row in matrix.iter_mut() {
        for cell in row.iter_mut().take(80).skip(40) {
            *cell = 20;
        }
    }
    let omr = sheet::detect_bubble_marks(&matrix, &sheet::OmrEngineOptions::default());
    assert_eq!(omr.recognized_answer, "B", "应识别出第 2 个选项");

    let region = |key: Option<&str>| sheet::SheetRegion {
        id: "1".into(),
        question_no: "1".into(),
        title: String::new(),
        kind: sheet::SheetQuestionType::Objective,
        full_score: 5.0,
        rect: sheet::NormalizedRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 },
        standard_answer: key.map(Into::into),
        option_count: Some(4),
        rubric: None,
    };
    let graded = sheet::grade_objective_region_from_matrix(&region(Some("B")), &matrix);
    assert_eq!(graded.awarded_score, 5.0, "与标准答案一致应得满分");
    let refused = sheet::grade_objective_region_from_matrix(&region(None), &matrix);
    assert_eq!(refused.awarded_score, 0.0);
    assert_eq!(refused.confidence, 0.0, "没有标准答案时不应给出有把握的判定");
    assert!(refused.comment.contains("未配置标准答案"), "评语应说明拒绝判分的原因：{}", refused.comment);
}
