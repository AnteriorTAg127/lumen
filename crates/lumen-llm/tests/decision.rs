//! Jev 决策协议的本地回放：请求形状、端点拼接、错误码与入参校验。

use lumen_core::models::{Provider, ProviderKind};
use lumen_llm::decision::{answer_of, decide, Question};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn serve_once(response: String) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定端口");
    let port = listener.local_addr().expect("地址").port();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("接受连接");
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let read = socket.read(&mut buf).await.expect("读请求");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..read]);
            let text = String::from_utf8_lossy(&raw).to_string();
            if let Some(split) = text.find("\r\n\r\n") {
                let header_len = split + 4;
                let length = text[..split]
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.eq_ignore_ascii_case("content-length") {
                            value.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                if raw.len() >= header_len + length {
                    break;
                }
            }
        }
        socket.write_all(response.as_bytes()).await.expect("写响应");
        socket.flush().await.ok();
        String::from_utf8_lossy(&raw).to_string()
    });
    (port, handle)
}

fn json_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn jev(base_url: String) -> Provider {
    Provider {
        id: "prov_jev".into(),
        name: "Jev".into(),
        kind: ProviderKind::Jev,
        base_url,
        api_key: Some("jev-key".into()),
        headers: Default::default(),
        enabled: true,
        models: Vec::new(),
        created_at: lumen_core::time::now_iso(),
        updated_at: lumen_core::time::now_iso(),
    }
}

fn body_of(raw: &str) -> serde_json::Value {
    let split = raw.find("\r\n\r\n").expect("请求头结束");
    serde_json::from_str(&raw[split + 4..]).expect("请求体是 JSON")
}

#[tokio::test]
async fn posts_questions_and_parses_answers() {
    let body = r#"{"code":0,"message":"ok","model":"typesafe/jev-1.13","data":{
        "is_bug":{"answer":true,"reasoning":"表头丢失属于缺陷"},
        "team":{"answer":"infra","reasoning":"导出链路"},
        "urgency":{"answer":4,"reasoning":"影响对账"}}}"#;
    let (port, handle) = serve_once(json_response(body)).await;

    let questions = vec![
        Question::Bool {
            id: "is_bug".into(),
            instructions: "是不是缺陷？".into(),
        },
        Question::Choice {
            id: "team".into(),
            instructions: "谁来处理？".into(),
            criteria: vec!["billing".into(), "infra".into()],
        },
        Question::Score {
            id: "urgency".into(),
            instructions: "多急？".into(),
            criteria: vec!["Low".into(), "High".into()],
        },
    ];
    let decision = decide(
        &jev(format!("http://127.0.0.1:{port}/api/v1")),
        "typesafe/jev-1.13",
        serde_json::json!({"title":"表头丢失"}),
        questions,
    )
    .await
    .expect("决策成功");

    assert_eq!(decision.model.as_deref(), Some("typesafe/jev-1.13"));
    assert_eq!(
        answer_of(&decision, "team").and_then(|v| v.as_str()),
        Some("infra")
    );
    assert_eq!(
        answer_of(&decision, "is_bug").and_then(|v| v.as_bool()),
        Some(true)
    );

    let raw = handle.await.expect("服务器任务");
    assert!(
        raw.starts_with("POST /api/v1/decisions "),
        "实际请求：{raw}"
    );
    assert!(
        raw.to_ascii_lowercase()
            .contains("authorization: bearer jev-key"),
        "缺少鉴权头：{raw}"
    );
    let payload = body_of(&raw);
    assert_eq!(payload["model"], "typesafe/jev-1.13");
    assert_eq!(payload["state"]["title"], "表头丢失");
    assert_eq!(payload["questions"]["is_bug"]["type"], "noul");
    assert_eq!(payload["questions"]["team"]["criteria"][1], "infra");
    assert_eq!(payload["questions"]["urgency"]["type"], "score");
}

#[tokio::test]
async fn non_zero_code_is_reported_with_message() {
    let body = r#"{"code":402,"message":"insufficient balance"}"#;
    let (port, handle) = serve_once(json_response(body)).await;
    let error = decide(
        &jev(format!("http://127.0.0.1:{port}")),
        "typesafe/jev-1.13",
        serde_json::json!({}),
        vec![Question::Bool {
            id: "q".into(),
            instructions: "问".into(),
        }],
    )
    .await
    .expect_err("业务错误");
    handle.await.ok();
    let text = error.to_string();
    assert!(text.contains("402"), "错误文案：{text}");
    assert!(text.contains("insufficient balance"), "错误文案：{text}");
}

#[tokio::test]
async fn base_without_version_still_hits_decisions() {
    let body = r#"{"code":0,"data":{"q":{"answer":false}}}"#;
    let (port, handle) = serve_once(json_response(body)).await;
    decide(
        &jev(format!("http://127.0.0.1:{port}")),
        "m",
        serde_json::json!({}),
        vec![Question::Text {
            id: "q".into(),
            instructions: "说点什么".into(),
        }],
    )
    .await
    .expect("决策成功");
    let raw = handle.await.expect("服务器任务");
    assert!(raw.starts_with("POST /decisions "), "实际请求：{raw}");
}

#[tokio::test]
async fn rejects_bad_input_without_touching_network() {
    let provider = jev("http://127.0.0.1:1".into());
    let empty = decide(&provider, "m", serde_json::json!({}), Vec::new())
        .await
        .expect_err("没有题目");
    assert_eq!(empty.code(), "bad_request");

    let duplicated = decide(
        &provider,
        "m",
        serde_json::json!({}),
        vec![
            Question::Bool {
                id: "same".into(),
                instructions: "问".into(),
            },
            Question::Bool {
                id: "same".into(),
                instructions: "再问".into(),
            },
        ],
    )
    .await
    .expect_err("id 重复");
    assert!(
        duplicated.to_string().contains("重复"),
        "错误：{duplicated}"
    );

    let too_many: Vec<Question> = (0..41)
        .map(|index| Question::Bool {
            id: format!("q{index}"),
            instructions: "问".into(),
        })
        .collect();
    let over = decide(&provider, "m", serde_json::json!({}), too_many)
        .await
        .expect_err("题数超限");
    assert_eq!(over.code(), "bad_request");

    // 不是 Jev 提供商时直接拒绝，避免把决策请求打到对话端点上。
    let mut openai = provider.clone();
    openai.kind = ProviderKind::OpenAi;
    let wrong = decide(
        &openai,
        "m",
        serde_json::json!({}),
        vec![Question::Bool {
            id: "q".into(),
            instructions: "问".into(),
        }],
    )
    .await
    .expect_err("协议不匹配");
    assert_eq!(wrong.code(), "config_error");
}
