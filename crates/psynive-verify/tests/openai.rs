use super::*;
use serde_json::json;

#[test]
fn openai_request_includes_system_effort_and_optional_schema() {
    let model = Model {
        id: "gpt-6-luna".into(),
        effort: "medium".into(),
    };
    let messages = [json!({"role": "user", "content": "hello"})];
    let plain = request(&model, "sys", &messages, None).unwrap();
    assert_eq!(plain["model"], "gpt-6-luna");
    assert_eq!(plain["reasoning_effort"], "medium");
    assert_eq!(
        plain["messages"][0],
        json!({"role": "system", "content": "sys"})
    );
    assert_eq!(plain["messages"][1], messages[0]);
    assert!(plain.get("response_format").is_none());

    let schema = r#"{"type":"object","required":["ok"],"additionalProperties":false,"properties":{"ok":{"type":"boolean"}}}"#;
    let structured = request(&model, "sys", &messages, Some(schema)).unwrap();
    assert_eq!(
        structured["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "persona_response",
                "strict": true,
                "schema": serde_json::from_str::<Value>(schema).unwrap(),
            }
        })
    );
}

#[test]
fn openai_parse_extracts_text_usage_and_errors() {
    let ok = json!({
        "model": "gpt-6-luna",
        "choices": [{
            "message": {"content": "{\"ok\":true}"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 120,
            "completion_tokens": 45,
            "prompt_tokens_details": {"cached_tokens": 80},
            "completion_tokens_details": {"reasoning_tokens": 30}
        }
    });
    let call = parse(200, ok.to_string().as_bytes());
    assert_eq!(call.model.as_deref(), Some("gpt-6-luna"));
    let reply = call.result.unwrap();
    assert_eq!(reply.text, "{\"ok\":true}");
    assert_eq!(reply.stop_reason.as_deref(), Some("stop"));
    assert_eq!(reply.usage.input_tokens, Some(120));
    assert_eq!(reply.usage.output_tokens, Some(45));
    assert_eq!(reply.usage.cached_input_tokens, Some(80));
    assert_eq!(reply.usage.reasoning_output_tokens, Some(30));

    let auth = parse(401, br#"{"error":{"message":"bad key"}}"#);
    assert_eq!(auth.result.unwrap_err().kind, ApiErrorKind::Authentication);

    let server = parse(503, br#"{"error":{"message":"overloaded"}}"#);
    assert_eq!(
        server.result.unwrap_err().kind,
        ApiErrorKind::HttpStatus(503)
    );

    let empty = parse(200, br#"{"choices":[{"message":{"content":""}}]}"#);
    assert_eq!(
        empty.result.unwrap_err().kind,
        ApiErrorKind::InvalidResponse
    );

    let with_err = parse(
        200,
        br#"{"error":{"message":"boom"},"choices":[{"message":{"content":"hi"}}]}"#,
    );
    assert_eq!(
        with_err.result.unwrap_err().kind,
        ApiErrorKind::InvalidResponse
    );
}

#[test]
fn openai_authentication_is_required_and_redacted() {
    let empty = Credentials::default();
    let Err(error) = OpenAi::new(&empty, HttpSettings::RUN) else {
        panic!("missing OPENAI_API_KEY accepted");
    };
    assert!(error.to_string().contains("OPENAI_API_KEY"));

    let credentials = Credentials {
        openai_key: Some("sk-openai-secret-value".into()),
        ..Credentials::default()
    };
    assert!(OpenAi::new(&credentials, HttpSettings::RUN).is_ok());
    assert_eq!(
        credentials.redact("leak sk-openai-secret-value here"),
        "leak [REDACTED] here"
    );
}

#[test]
fn refuses_partial_or_filtered_content() {
    for reason in ["length", "content_filter"] {
        let body = json!({"choices":[{"finish_reason":reason,"message":{"content":"partial"}}],"usage":{"completion_tokens":9}});
        let call = parse(200, body.to_string().as_bytes());
        assert_eq!(call.termination, Some(reason));
        assert_eq!(
            call.result.as_ref().unwrap().stop_reason.as_deref(),
            call.termination
        );
        assert_eq!(
            call.checked().result.unwrap_err().usage.output_tokens,
            Some(9)
        );
    }
}
