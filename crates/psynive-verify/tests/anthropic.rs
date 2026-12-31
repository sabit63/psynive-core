use super::*;

#[test]
fn bodies_and_beta_are_model_specific() {
    let messages = [json!({"role":"user","content":"hello"})];
    for id in [
        "claude-fable-5-2",
        "claude-fable-5-1",
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ] {
        let model = Model {
            id: id.into(),
            effort: "high".into(),
        };
        for disabled in [false, true] {
            for schema in [None, Some(r#"{"type":"object"}"#)] {
                let (body, headers) =
                    request(&model, "instructions", &messages, schema, disabled).unwrap();
                let mut expected = json!({
                    "model":id,"max_tokens":128_000,"messages":messages,
                    "system":[{"type":"text","text":"instructions"}],
                    "thinking":{"type":"adaptive"},"output_config":{"effort":"high"}
                });
                if schema.is_some() {
                    expected["system"][0]["cache_control"] = json!({"type":"ephemeral"});
                    expected["output_config"]["format"] =
                        json!({"type":"json_schema","schema":{"type":"object"}});
                }
                if !disabled && id != "claude-haiku-5-5" {
                    expected["fallbacks"] = json!("default");
                    assert_eq!(headers["anthropic-beta"], "server-side-fallback-2026-07-01");
                } else {
                    assert!(!headers.contains_key("anthropic-beta"));
                }
                assert_eq!(body, expected);
            }
        }
    }
}

#[test]
fn parses_text_model_and_usage() {
    let envelope = json!({"model":"fallback","extra":1,"stop_reason":"end_turn",
        "content":[{"type":"text","text":"a"},{"type":"thinking","text":"omit"},{"type":"text","text":"b"}],
        "usage":{"input_tokens":5,"output_tokens":20,"cache_read_input_tokens":3,"cache_creation_input_tokens":7,"output_tokens_details":{"thinking_tokens":9}}
    });
    let call = parse(200, envelope.to_string().as_bytes());
    assert_eq!(call.model.as_deref(), Some("fallback"));
    let reply = call.result.unwrap();
    assert_eq!(reply.text, "ab");
    assert_eq!(reply.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(
        reply.usage,
        TokenUsage {
            input_tokens: Some(15),
            output_tokens: Some(20),
            cached_input_tokens: Some(3),
            reasoning_output_tokens: Some(9)
        }
    );
    let no_cache = parse(
        200,
        br#"{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":12}}"#,
    )
    .result
    .unwrap();
    assert_eq!(
        no_cache.usage,
        TokenUsage {
            input_tokens: Some(12),
            ..Default::default()
        }
    );
    assert_eq!(
        usage(&json!({"input_tokens":5,"cache_read_input_tokens":null})).input_tokens,
        Some(5)
    );
    assert_eq!(
        usage(&json!({"input_tokens":i64::MAX,"cache_read_input_tokens":1})).input_tokens,
        None
    );
}

#[test]
fn empty_text_blocks_do_not_discard_other_text() {
    let body = br#"{"content":[{"type":"text","text":"partial"},{"type":"text","text":""}]}"#;
    assert_eq!(parse(200, body).result.unwrap().text, "partial");
}

#[test]
fn errors_keep_usage_and_map_status_codes() {
    for body in [
        "bad",
        r#"{"content":[]}"#,
        r#"{"content":[{"type":"text","text":""}]}"#,
        r#"{"content":[{"type":"text","text":"ok"}],"error":{"message":"failed"}}"#,
        r#"{"content":[{"type":"thinking"}]}"#,
    ] {
        assert_eq!(
            parse(200, body.as_bytes()).result.unwrap_err().kind,
            ApiErrorKind::InvalidResponse
        );
    }
    let body=br#"{"stop_reason":"refusal","content":[{"type":"text","text":"no"}],"usage":{"output_tokens":7}}"#;
    let err = parse(200, body).result.unwrap_err();
    assert_eq!(err.kind, ApiErrorKind::InvalidResponse);
    assert_eq!(err.usage.output_tokens, Some(7));
    for code in [401, 403] {
        assert_eq!(
            parse(code, b"").result.unwrap_err().kind,
            ApiErrorKind::Authentication
        );
    }
    for code in [302, 400, 429, 503] {
        assert_eq!(
            parse(code, b"").result.unwrap_err().kind,
            ApiErrorKind::HttpStatus(code)
        );
    }
}

#[test]
fn retries_only_transient_failures_without_real_delays() {
    use ApiErrorKind::*;
    for kind in [
        HttpStatus(429),
        HttpStatus(500),
        HttpStatus(599),
        Connection,
        Timeout,
    ] {
        let mut delays = Vec::new();
        let mut attempts = 0;
        retry(
            HttpSettings::RUN.max_attempts,
            || {
                attempts += 1;
                Call::failed(kind)
            },
            |d| delays.push(d.as_secs()),
        );
        assert_eq!(attempts, 3);
        assert_eq!(delays, [2, 5]);
    }
    for kind in [Authentication, HttpStatus(400), InvalidResponse] {
        retry(
            HttpSettings::RUN.max_attempts,
            || Call::failed(kind),
            |_| panic!("unexpected retry"),
        );
    }
}

#[test]
fn authentication_is_required_and_never_printed() {
    let empty = Credentials::default();
    let Err(error) = Anthropic::new(&empty, false, HttpSettings::RUN) else {
        panic!("missing credentials accepted")
    };
    assert!(error.to_string().contains("ANTHROPIC_API_KEY"));
    let mut credentials = Credentials {
        key: Some("test-key".into()),
        token: Some("test-token".into()),
        oauth_token: Some("oauth-secret".into()),
        openai_key: None,
    };
    let headers = credentials.headers().unwrap();
    assert_eq!(headers["anthropic-version"], "2026-10-21");
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(headers["x-api-key"], "test-key");
    assert!(!headers.contains_key("authorization"));
    assert!(!format!("{headers:?}").contains("test-key"));
    assert_eq!(
        credentials.redact("test-key test-token oauth-secret"),
        "[REDACTED] [REDACTED] [REDACTED]"
    );
    credentials.key = None;
    assert_eq!(
        credentials.headers().unwrap()["authorization"],
        "Bearer test-token"
    );
    credentials.key = Some("invalid-secret\n".into());
    let error = credentials.headers().unwrap_err();
    assert!(!error.to_string().contains("invalid-secret"));
}

#[test]
fn run_reports_response_body_on_stderr() {
    let credentials = Credentials::default();
    let body = "会話".repeat(251);
    assert_eq!(
        HttpSettings::RUN.error_message(200, body.as_bytes(), &credentials),
        format!("HTTP 200 {}", "会話".repeat(250))
    );
}

#[test]
fn incomplete_reply_is_not_retried_or_accepted() {
    let body=br#"{"stop_reason":"max_tokens","content":[{"type":"text","text":"partial"}],"usage":{"output_tokens":7}}"#;
    let mut calls = 0;
    let call = retry(
        3,
        || {
            calls += 1;
            parse(200, body)
        },
        |_| panic!("unexpected retry"),
    );
    assert_eq!(calls, 1);
    assert_eq!(call.termination, Some("max_tokens"));
    assert_eq!(
        call.result.as_ref().unwrap().stop_reason.as_deref(),
        call.termination
    );
    assert_eq!(
        call.checked().result.unwrap_err().usage.output_tokens,
        Some(7)
    );
}
