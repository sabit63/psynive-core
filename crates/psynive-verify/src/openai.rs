use crate::{
    Result,
    anthropic::{Credentials, HttpSettings, retry},
    runner::{Call, Llm, Model},
};
use psynive_core::{ApiError, ApiErrorKind, ReflectionReply, TokenUsage};
use reqwest::{
    blocking::Client,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{env, thread};

pub struct OpenAi<'a> {
    settings: HttpSettings,
    client: Client,
    url: String,
    credentials: &'a Credentials,
}

impl<'a> OpenAi<'a> {
    pub fn new(credentials: &'a Credentials, settings: HttpSettings) -> Result<Self> {
        let key = credentials
            .openai_key
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or("Set OPENAI_API_KEY.")?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| "Credentials contain invalid characters.")?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("authorization", auth);
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        let base = env::var("OPENAI_BASE_URL").unwrap_or_else(|_| "https://api.openai.com".into());
        let base = base.trim_end_matches('/');
        let version = if base.ends_with("/v1") { "" } else { "/v1" };
        let client = Client::builder()
            .default_headers(headers)
            .timeout(settings.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| "Cannot initialize the HTTP client.")?;
        Ok(Self {
            settings,
            client,
            url: format!("{base}{version}/chat/completions"),
            credentials,
        })
    }

    fn post(&self, body: &str) -> Call {
        let response = match self.client.post(&self.url).body(body.to_owned()).send() {
            Ok(r) => r,
            Err(e) => return transport_error(&e),
        };
        let status = response.status().as_u16();
        let bytes = match crate::read_response(response) {
            Ok(bytes) => bytes,
            Err(error) => return Call::failed(HttpSettings::read_error(&error)),
        };
        let call = parse(status, &bytes);
        if call.result.is_err() {
            eprintln!(
                "{}",
                self.settings
                    .error_message(status, &bytes, self.credentials)
            );
        }
        call
    }
}

fn transport_error(error: &reqwest::Error) -> Call {
    let kind = if error.is_timeout() {
        ApiErrorKind::Timeout
    } else if error.is_builder() || error.is_decode() {
        ApiErrorKind::InvalidResponse
    } else {
        ApiErrorKind::Connection
    };
    eprintln!("HTTP request failed: {kind:?}");
    Call::failed(kind)
}

impl Llm for OpenAi<'_> {
    fn send(&self, model: &Model, system: &str, messages: &[Value], schema: Option<&str>) -> Call {
        let Ok(body) = request(model, system, messages, schema) else {
            return Call::failed(ApiErrorKind::InvalidResponse);
        };
        let body = body.to_string();
        retry(
            self.settings.max_attempts,
            || self.post(&body),
            thread::sleep,
        )
    }
}

fn request(
    model: &Model,
    system: &str,
    messages: &[Value],
    schema: Option<&str>,
) -> serde_json::Result<Value> {
    let mut all_messages = Vec::with_capacity(messages.len() + 1);
    all_messages.push(json!({"role": "system", "content": system}));
    all_messages.extend_from_slice(messages);
    let mut body = json!({
        "model": model.id,
        "messages": all_messages,
        "reasoning_effort": model.effort,
    });
    if let Some(schema) = schema {
        let schema: Value = serde_json::from_str(schema)?;
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {
                "name": "persona_response",
                "strict": true,
                "schema": schema,
            }
        });
    }
    Ok(body)
}

fn usage(value: &Value) -> TokenUsage {
    fn count(v: &Value) -> Option<u64> {
        v.as_u64().filter(|n| *n <= i64::MAX as u64)
    }
    TokenUsage {
        input_tokens: count(&value["prompt_tokens"]),
        output_tokens: count(&value["completion_tokens"]),
        cached_input_tokens: count(&value["prompt_tokens_details"]["cached_tokens"]),
        reasoning_output_tokens: count(&value["completion_tokens_details"]["reasoning_tokens"]),
    }
}

fn parse(status: u16, bytes: &[u8]) -> Call {
    let envelope: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let usage = usage(&envelope["usage"]);
    let model = envelope["model"].as_str().map(str::to_owned);
    let choice = &envelope["choices"][0];
    let stop_reason = choice["finish_reason"].as_str().map(str::to_owned);
    let text = choice["message"]["content"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let result = match (status, text) {
        (200..=299, Some(text)) if envelope["error"].is_null() => Ok(ReflectionReply {
            text,
            usage,
            stop_reason,
        }),
        (200..=299, _) => Err(ApiError {
            kind: ApiErrorKind::InvalidResponse,
            usage,
        }),
        (401 | 403, _) => Err(ApiError {
            kind: ApiErrorKind::Authentication,
            usage,
        }),
        _ => Err(ApiError {
            kind: ApiErrorKind::HttpStatus(status),
            usage,
        }),
    };
    Call { model, result }
}

#[cfg(test)]
#[path = "../tests/openai.rs"]
mod tests;
