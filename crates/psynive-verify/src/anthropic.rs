use crate::{
    Result,
    runner::{Call, Llm, Model},
};
use psynive_core::{ApiError, ApiErrorKind, ReflectionReply, TokenUsage};
use reqwest::{
    blocking::Client,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::{env, thread, time::Duration};

#[derive(Default)]
pub struct Credentials {
    pub key: Option<String>,
    pub token: Option<String>,
    pub oauth_token: Option<String>,
    pub openai_key: Option<String>,
}

impl Credentials {
    pub fn from_env() -> Self {
        Self {
            key: env::var("ANTHROPIC_API_KEY").ok(),
            token: env::var("ANTHROPIC_AUTH_TOKEN").ok(),
            oauth_token: env::var("CLAUDE_CODE_OAUTH_TOKEN").ok(),
            openai_key: env::var("OPENAI_API_KEY").ok(),
        }
    }

    pub fn redact(&self, text: &str) -> String {
        let mut safe = text.to_owned();
        for secret in [&self.key, &self.token, &self.oauth_token, &self.openai_key]
            .into_iter()
            .flatten()
            .filter(|v| !v.is_empty())
        {
            safe = safe.replace(secret, "[REDACTED]");
        }
        safe
    }

    fn headers(&self) -> Result<HeaderMap> {
        let (name, value) = if let Some(key) = self.key.as_deref().filter(|s| !s.is_empty()) {
            ("x-api-key", key.to_owned())
        } else if let Some(token) = self.token.as_deref().filter(|s| !s.is_empty()) {
            ("authorization", format!("Bearer {token}"))
        } else {
            return Err("Set ANTHROPIC_API_KEY.".into());
        };
        let mut auth =
            HeaderValue::from_str(&value).map_err(|_| "Credentials contain invalid characters.")?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(name, auth);
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("anthropic-version", HeaderValue::from_static("2026-10-21"));
        Ok(headers)
    }
}

pub struct HttpSettings {
    pub(crate) timeout: Duration,
    pub(crate) max_attempts: usize,
}

impl HttpSettings {
    pub const RUN: Self = Self {
        timeout: Duration::from_secs(600),
        max_attempts: 3,
    };

    pub(crate) fn read_error(error: &std::io::Error) -> ApiErrorKind {
        match error.kind() {
            std::io::ErrorKind::InvalidData => ApiErrorKind::InvalidResponse,
            std::io::ErrorKind::TimedOut => ApiErrorKind::Timeout,
            _ if error
                .get_ref()
                .and_then(|e| e.downcast_ref::<reqwest::Error>())
                .is_some_and(reqwest::Error::is_timeout) =>
            {
                ApiErrorKind::Timeout
            }
            _ => ApiErrorKind::Connection,
        }
    }

    pub(crate) fn error_message(
        &self,
        status: u16,
        bytes: &[u8],
        credentials: &Credentials,
    ) -> String {
        let safe = credentials.redact(&String::from_utf8_lossy(bytes));
        format!(
            "HTTP {status} {}",
            safe.chars().take(500).collect::<String>()
        )
    }
}

pub struct Anthropic<'a> {
    settings: HttpSettings,
    client: Client,
    url: String,
    credentials: &'a Credentials,
    no_fallbacks: bool,
}

impl<'a> Anthropic<'a> {
    pub fn new(
        credentials: &'a Credentials,
        no_fallbacks: bool,
        settings: HttpSettings,
    ) -> Result<Self> {
        let headers = credentials.headers()?;
        let base =
            env::var("ANTHROPIC_BASE_URL").unwrap_or_else(|_| "https://api.anthropic.com".into());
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
            url: format!("{}/v1/messages", base.trim_end_matches('/')),
            credentials,
            no_fallbacks,
        })
    }
}

impl HttpSettings {
    pub(crate) fn post(
        &self,
        request: reqwest::blocking::RequestBuilder,
        credentials: &Credentials,
        parse: fn(u16, &[u8]) -> Call,
    ) -> Call {
        let response = match request.send() {
            Ok(r) => r,
            Err(e) => return transport_error(&e),
        };
        let status = response.status().as_u16();
        let bytes = match crate::read_response(response) {
            Ok(bytes) => bytes,
            Err(error) => return Call::failed(HttpSettings::read_error(&error)),
        };
        let call = parse(status, &bytes);
        if call.result.is_err() && call.termination.is_none() {
            eprintln!("{}", self.error_message(status, &bytes, credentials));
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

impl Llm for Anthropic<'_> {
    fn send(&self, model: &Model, system: &str, messages: &[Value], schema: Option<&str>) -> Call {
        let Ok((body, headers)) = request(model, system, messages, schema, self.no_fallbacks)
        else {
            return Call::failed(ApiErrorKind::InvalidResponse);
        };
        let body = body.to_string();
        retry(
            self.settings.max_attempts,
            || {
                self.settings.post(
                    self.client
                        .post(&self.url)
                        .headers(headers.clone())
                        .body(body.clone()),
                    self.credentials,
                    parse,
                )
            },
            thread::sleep,
        )
    }
}

pub(crate) fn retry(
    max_attempts: usize,
    mut post: impl FnMut() -> Call,
    mut sleep: impl FnMut(Duration),
) -> Call {
    let mut call = post();
    for seconds in [2, 5].into_iter().take(max_attempts.saturating_sub(1)) {
        if !matches!(
            &call.result,
            Err(ApiError {
                kind: ApiErrorKind::Timeout
                    | ApiErrorKind::Connection
                    | ApiErrorKind::HttpStatus(429 | 500..=599),
                ..
            })
        ) {
            break;
        }
        sleep(Duration::from_secs(seconds));
        call = post();
    }
    call
}

fn request(
    model: &Model,
    system: &str,
    messages: &[Value],
    schema: Option<&str>,
    no_fallbacks: bool,
) -> serde_json::Result<(Value, HeaderMap)> {
    let mut body = json!({
        "model":model.id, "max_tokens":128_000,
        "system":[{"type":"text","text":system}], "messages":messages,
        "thinking":{"type":"adaptive"}, "output_config":{"effort":model.effort}
    });
    if let Some(schema) = schema {
        let schema: Value = serde_json::from_str(schema)?;
        body["system"][0]["cache_control"] = json!({"type":"ephemeral"});
        body["output_config"]["format"] = json!({"type":"json_schema","schema":schema});
    }
    let mut headers = HeaderMap::new();
    if !no_fallbacks
        && matches!(
            model.id.as_str(),
            "claude-fable-5-2"
                | "claude-fable-5-1"
                | "claude-opus-5-5"
                | "claude-opus-5"
                | "claude-sonnet-5-5"
        )
    {
        body["fallbacks"] = json!("default");
        headers.insert(
            "anthropic-beta",
            HeaderValue::from_static("server-side-fallback-2026-07-01"),
        );
    }
    Ok((body, headers))
}

pub(crate) fn usage(value: &Value) -> TokenUsage {
    fn count(v: &Value) -> Option<u64> {
        v.as_u64().filter(|n| *n <= i64::MAX as u64)
    }
    let cache = |v: &Value| if v.is_null() { Some(0) } else { count(v) };
    let input_tokens = count(&value["input_tokens"]).and_then(|n| {
        n.checked_add(cache(&value["cache_creation_input_tokens"])?)?
            .checked_add(cache(&value["cache_read_input_tokens"])?)
            .filter(|n| *n <= i64::MAX as u64)
    });
    TokenUsage {
        input_tokens,
        output_tokens: count(&value["output_tokens"]),
        cached_input_tokens: count(&value["cache_read_input_tokens"]),
        reasoning_output_tokens: count(&value["output_tokens_details"]["thinking_tokens"]),
    }
}

fn parse(status: u16, bytes: &[u8]) -> Call {
    let envelope: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let usage = usage(&envelope["usage"]);
    let model = envelope["model"].as_str().map(str::to_owned);
    let stop_reason = envelope["stop_reason"].as_str().map(str::to_owned);
    let text = envelope["content"].as_array().and_then(|items| {
        items
            .iter()
            .filter(|b| b["type"] == "text")
            .map(|b| b["text"].as_str())
            .collect::<Option<String>>()
            .filter(|text| !text.is_empty())
    });
    let result = match (status, text) {
        (200..=299, Some(text))
            if envelope["error"].is_null() && stop_reason.as_deref() != Some("refusal") =>
        {
            Ok(ReflectionReply {
                text,
                usage,
                stop_reason,
            })
        }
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
    Call::new(model, result, crate::runner::incomplete(&envelope))
}

#[cfg(test)]
#[path = "../tests/anthropic.rs"]
mod tests;
