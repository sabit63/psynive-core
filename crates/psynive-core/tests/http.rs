use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

fn generator(provider: Provider, base_url: String) -> HttpReflectionGenerator {
    GeneratorSettings {
        enabled: true,
        provider,
        model: "any-model".into(),
        api_key_env: "KEY".into(),
        base_url: Some(base_url),
        effort: Some("custom".into()),
        timeout_secs: 3,
        input_limit_bytes: 100_000,
    }
    .build(&|_| Some("test-key".into()))
    .unwrap()
    .unwrap()
}

fn response(provider: Provider) -> Value {
    match provider {
        Provider::Anthropic => {
            json!({"content":[{"type":"thinking"},{"type":"text","text":"ok"}],"stop_reason":"end","usage":{"input_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":2,"output_tokens":4,"output_tokens_details":{"thinking_tokens":1}}})
        }
        Provider::OpenAi => {
            json!({"choices":[{"message":{"content":"ok"},"finish_reason":"end"}],"usage":{"prompt_tokens":10,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens_details":{"reasoning_tokens":1}}})
        }
    }
}

fn check(provider: Provider, path: &str, headers: &str, body: Value, r: &ReflectionRequest) {
    assert_eq!(body["model"], "any-model");
    assert!(body.get("fallbacks").is_none());
    let schema: Value = serde_json::from_str(r.response_schema).unwrap();
    match provider {
        Provider::Anthropic => {
            assert_eq!(path, "/v1/messages");
            assert!(headers.contains("x-api-key: test-key"));
            assert!(headers.contains("anthropic-version: 2026-10-21"));
            assert_eq!(body["max_tokens"], 128_000);
            assert_eq!(body["system"], r.instructions);
            assert_eq!(body["messages"][0]["content"], r.input);
            assert_eq!(body["output_config"]["format"]["schema"], schema);
            assert_eq!(body["output_config"]["effort"], "custom");
        }
        Provider::OpenAi => {
            assert_eq!(path, "/v1/chat/completions");
            assert!(headers.contains("authorization: Bearer test-key"));
            assert_eq!(body["messages"][0]["content"], r.instructions);
            assert_eq!(body["messages"][1]["content"], r.input);
            assert_eq!(body["response_format"]["json_schema"]["schema"], schema);
            assert_eq!(body["response_format"]["json_schema"]["strict"], true);
            assert_eq!(body["reasoning_effort"], "custom");
        }
    }
}

fn exchange(provider: Provider, status: u16, envelope: Value) -> Result<ReflectionReply, ApiError> {
    let r = ReflectionRequest::reflection("test input".into(), 1, 0);
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            eprintln!("TCP bind denied; checking the built request and response parser in memory");
            let g = generator(provider, "http://127.0.0.1/v1".into());
            return g.call(&r, &Cancel::new(), |req| async move {
                let headers = req
                    .headers()
                    .iter()
                    .map(|(k, v)| format!("{k}: {}\n", v.to_str().unwrap()))
                    .collect::<String>();
                let body = serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap();
                check(
                    provider,
                    req.url().path(),
                    &headers,
                    body,
                    &ReflectionRequest::reflection("test input".into(), 1, 0),
                );
                Ok((status, envelope.to_string().into_bytes()))
            });
        }
        Err(e) => panic!("{e}"),
    };
    let g = generator(
        provider,
        format!("http://{}/v1", listener.local_addr().unwrap()),
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).unwrap() > 0)
        }
        let len = headers
            .lines()
            .find_map(|l| l.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut bytes = vec![0; len];
        reader.read_exact(&mut bytes).unwrap();
        let body = envelope.to_string();
        write!(
            stream,
            "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        (headers, bytes)
    });
    let result = g.generate(&r, &Cancel::new());
    let (headers, bytes) = server.join().unwrap();
    check(
        provider,
        headers.split_whitespace().nth(1).unwrap(),
        &headers,
        serde_json::from_slice(&bytes).unwrap(),
        &r,
    );
    result
}

#[test]
fn messages_and_chat_completions() {
    for p in [Provider::Anthropic, Provider::OpenAi] {
        let reply = exchange(p, 200, response(p)).unwrap();
        assert_eq!(reply.text, "ok");
        assert_eq!(reply.stop_reason.as_deref(), Some("end"));
        assert_eq!(
            reply.usage,
            TokenUsage {
                input_tokens: Some(10),
                output_tokens: Some(4),
                cached_input_tokens: Some(3),
                reasoning_output_tokens: Some(1)
            }
        );
        for (status, kind) in [
            (401, Kind::Authentication),
            (429, Kind::HttpStatus(429)),
            (200, Kind::InvalidResponse),
        ] {
            let mut error = response(p);
            error["error"] = json!({"message":"failed"});
            assert_eq!(
                exchange(p, status, error),
                Err(ApiError {
                    kind,
                    usage: reply.usage
                })
            );
        }
        let cancel = Cancel::new();
        cancel.cancel();
        let g = generator(p, "http://127.0.0.1:1".into());
        assert_eq!(
            g.generate(&ReflectionRequest::reflection("test".into(), 1, 0), &cancel),
            Err(Kind::Cancelled.into())
        );
    }
}

#[test]
fn completed_response_keeps_usage_when_cancelled_in_the_same_poll() {
    for provider in [Provider::Anthropic, Provider::OpenAi] {
        let g = generator(provider, "http://127.0.0.1:1".into());
        let cancel = Cancel::new();
        let request = ReflectionRequest::reflection("test".into(), 1, 0);
        let bytes = serde_json::to_vec(&response(provider)).unwrap();
        let reply = g
            .call(&request, &cancel, |_| async {
                cancel.cancel();
                Ok((200, bytes))
            })
            .unwrap();
        assert_eq!(reply.text, "ok");
        assert_eq!(reply.usage.input_tokens, Some(10));
        assert_eq!(reply.usage.output_tokens, Some(4));
    }
}

#[test]
fn cancellation_drops_an_in_flight_request() {
    for provider in [Provider::Anthropic, Provider::OpenAi] {
        let g = generator(provider, "http://127.0.0.1:1".into());
        let cancel = Cancel::new();
        let request = ReflectionRequest::reflection("test".into(), 1, 0);
        let result = g.call(&request, &cancel, |_| async {
            cancel.cancel();
            tokio::time::sleep(Duration::from_secs(1)).await;
            panic!("request was not dropped")
        });
        assert_eq!(result, Err(Kind::Cancelled.into()));
    }
}

#[test]
fn usage_provider_matches_the_configured_protocol() {
    for (provider, expected) in [
        (Provider::Anthropic, "anthropic"),
        (Provider::OpenAi, "openai"),
    ] {
        assert_eq!(
            generator(provider, "http://127.0.0.1".into()).provider_id(),
            expected
        );
    }
}

#[test]
fn anthropic_requires_nonempty_combined_text_and_rejects_refusal() {
    let mut refused = response(Provider::Anthropic);
    refused["stop_reason"] = json!("refusal");
    let mut empty = response(Provider::Anthropic);
    empty["content"][0] = json!({"type":"text","text":""});
    assert_eq!(parse(Provider::Anthropic, 200, &empty).unwrap().text, "ok");
    empty["content"].as_array_mut().unwrap().truncate(1);
    for value in [refused, empty] {
        let error = parse(Provider::Anthropic, 200, &value).unwrap_err();
        assert_eq!(error.kind, Kind::InvalidResponse);
        assert_eq!(error.usage.output_tokens, Some(4));
    }
}

#[test]
fn response_size_is_checked_before_appending_the_chunk() {
    let limit = 16 * 1024 * 1024;
    let mut bytes = vec![0; limit - 1];
    append_response(&mut bytes, b"x").unwrap();
    assert_eq!(bytes.len(), limit);
    assert_eq!(
        append_response(&mut bytes, b"y").unwrap_err().kind,
        Kind::InvalidResponse
    );
    assert_eq!(bytes.len(), limit);
}
