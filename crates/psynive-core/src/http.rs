use crate::{
    ApiError, ApiErrorKind as Kind, Cancel, Error, GeneratorProvider as Provider,
    GeneratorSettings, ReflectionGenerator, ReflectionReply, ReflectionRequest, TokenUsage,
};
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::runtime::Runtime;

/// Synchronous Messages / Chat Completions adapter for both persona steps.
///
/// # Panics
///
/// Generating or dropping this adapter in a Tokio async task panics. Use
/// `spawn_blocking` or a dedicated thread for [`GeneratorSettings::build`],
/// generation, and drop, as well as for synchronous [`crate::Psynive`] operations.
pub struct HttpReflectionGenerator {
    settings: GeneratorSettings,
    url: Url,
    client: Client,
    headers: HeaderMap,
    runtime: Runtime,
}

fn append_response(bytes: &mut Vec<u8>, chunk: &[u8]) -> Result<(), ApiError> {
    if bytes.len().saturating_add(chunk.len()) > 16 * 1024 * 1024 {
        return Err(Kind::InvalidResponse.into());
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}

impl HttpReflectionGenerator {
    pub(crate) fn timeout_secs(&self) -> u32 {
        self.settings.timeout_secs
    }

    pub(crate) fn new(settings: &GeneratorSettings, key: String) -> crate::Result<Self> {
        if settings.input_limit_bytes == 0 {
            return Err(Error::Invalid("input_limit_bytes"));
        }
        let mut headers = HeaderMap::new();
        let (default, path, header, secret) = match settings.provider {
            Provider::Anthropic => {
                headers.insert("anthropic-version", HeaderValue::from_static("2026-10-21"));
                ("https://api.anthropic.com", "messages", "x-api-key", key)
            }
            Provider::OpenAi => (
                "https://api.openai.com",
                "chat/completions",
                "authorization",
                format!("Bearer {key}"),
            ),
        };
        let base = settings.base_url.as_deref().unwrap_or(default);
        let endpoint =
            memnive_core::HttpEndpoint::new(base, &settings.model, None, settings.timeout_secs)?;
        let base = endpoint.url().trim_end_matches('/');
        let version = if base.ends_with("/v1") { "" } else { "/v1" };
        let url = Url::parse(&format!("{base}{version}/{path}"))
            .map_err(|_| Error::Invalid("base_url"))?;
        let mut auth = HeaderValue::from_str(&secret).map_err(|_| Error::Invalid("API key"))?;
        auth.set_sensitive(true);
        headers.insert(header, auth);
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        let builder = Client::builder();
        #[cfg(test)]
        let builder = builder.no_proxy();
        let client = builder
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(endpoint.timeout())
            .build()
            .map_err(|_| Error::Invalid("HTTP client"))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(Error::Io)?;
        Ok(Self {
            settings: settings.clone(),
            url,
            client,
            headers,
            runtime,
        })
    }

    fn request(&self, r: &ReflectionRequest) -> Result<reqwest::Request, ApiError> {
        let schema: Value =
            serde_json::from_str(r.response_schema).map_err(|_| Kind::InvalidResponse)?;
        let model = &self.settings.model;
        let mut body = match self.settings.provider {
            Provider::Anthropic => {
                json!({"model":model,"max_tokens":128_000,"system":r.instructions,
                "messages":[{"role":"user","content":r.input}],
                "output_config":{"format":{"type":"json_schema","schema":schema}}})
            }
            Provider::OpenAi => json!({"model":model,
                "messages":[{"role":"system","content":r.instructions},{"role":"user","content":r.input}],
                "response_format":{"type":"json_schema","json_schema":{"name":"persona_response","strict":true,"schema":schema}}}),
        };
        if let Some(effort) = &self.settings.effort {
            match self.settings.provider {
                Provider::Anthropic => body["output_config"]["effort"] = json!(effort),
                Provider::OpenAi => body["reasoning_effort"] = json!(effort),
            }
        }
        self.client
            .post(self.url.clone())
            .headers(self.headers.clone())
            .body(body.to_string())
            .build()
            .map_err(|_| Kind::InvalidResponse.into())
    }

    async fn send(&self, request: reqwest::Request) -> Result<(u16, Vec<u8>), ApiError> {
        let mut response = self.client.execute(request).await.map_err(transport)?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            append_response(&mut bytes, &chunk)?;
        }
        Ok((status, bytes))
    }

    fn call<F>(
        &self,
        r: &ReflectionRequest,
        cancel: &Cancel,
        send: impl FnOnce(reqwest::Request) -> F,
    ) -> Result<ReflectionReply, ApiError>
    where
        F: Future<Output = Result<(u16, Vec<u8>), ApiError>>,
    {
        if cancel.is_cancelled() {
            return Err(Kind::Cancelled.into());
        }
        let request = self.request(r)?;
        self.runtime.block_on(async {
            let mut call = std::pin::pin!(send(request));
            loop {
                if cancel.is_cancelled() {
                    return Err(Kind::Cancelled.into());
                }
                if let Ok(result) = tokio::time::timeout(Duration::from_millis(20), &mut call).await
                {
                    // A completed response may carry billable usage even if cancellation raced it.
                    let (status, bytes) = result?;
                    let envelope = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                    return parse(self.settings.provider, status, &envelope);
                }
            }
        })
    }
}

fn transport(e: reqwest::Error) -> Kind {
    if e.is_timeout() {
        Kind::Timeout
    } else {
        Kind::Connection
    }
}

impl ReflectionGenerator for HttpReflectionGenerator {
    fn provider_id(&self) -> &str {
        match self.settings.provider {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
        }
    }
    fn model_id(&self) -> &str {
        &self.settings.model
    }
    fn input_limit_bytes(&self) -> u32 {
        self.settings.input_limit_bytes
    }
    fn generate(
        &self,
        r: &ReflectionRequest,
        cancel: &Cancel,
    ) -> Result<ReflectionReply, ApiError> {
        self.call(r, cancel, |request| self.send(request))
    }
}

fn count(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n <= i64::MAX as u64)
}

fn usage(provider: Provider, u: &Value) -> TokenUsage {
    match provider {
        Provider::OpenAi => TokenUsage {
            input_tokens: count(&u["prompt_tokens"]),
            output_tokens: count(&u["completion_tokens"]),
            cached_input_tokens: count(&u["prompt_tokens_details"]["cached_tokens"]),
            reasoning_output_tokens: count(&u["completion_tokens_details"]["reasoning_tokens"]),
        },
        Provider::Anthropic => {
            let cache = |v: &Value| if v.is_null() { Some(0) } else { count(v) };
            let input_tokens = count(&u["input_tokens"])
                .and_then(|n| {
                    n.checked_add(cache(&u["cache_creation_input_tokens"])?)?
                        .checked_add(cache(&u["cache_read_input_tokens"])?)
                })
                .filter(|n| *n <= i64::MAX as u64);
            TokenUsage {
                input_tokens,
                output_tokens: count(&u["output_tokens"]),
                cached_input_tokens: count(&u["cache_read_input_tokens"]),
                reasoning_output_tokens: count(&u["output_tokens_details"]["thinking_tokens"]),
            }
        }
    }
}

fn parse(provider: Provider, status: u16, v: &Value) -> Result<ReflectionReply, ApiError> {
    let usage = usage(provider, &v["usage"]);
    let error = |kind| ApiError { kind, usage };
    match status {
        401 | 403 => return Err(error(Kind::Authentication)),
        200..=299 => (),
        _ => return Err(error(Kind::HttpStatus(status))),
    }
    let invalid = error(Kind::InvalidResponse);
    if !v["error"].is_null() {
        return Err(invalid);
    }
    let (text, stop) = match provider {
        Provider::OpenAi => {
            let choice = &v["choices"][0];
            (
                choice["message"]["content"]
                    .as_str()
                    .ok_or(invalid)?
                    .to_owned(),
                &choice["finish_reason"],
            )
        }
        Provider::Anthropic => {
            if v["stop_reason"] == "refusal" {
                return Err(invalid);
            }
            let mut text = String::new();
            for block in v["content"].as_array().ok_or(invalid)? {
                if block["type"] == "text" {
                    text.push_str(block["text"].as_str().ok_or(invalid)?)
                }
            }
            (text, &v["stop_reason"])
        }
    };
    if text.is_empty() {
        return Err(invalid);
    }
    Ok(ReflectionReply {
        text,
        usage,
        stop_reason: stop.as_str().map(String::from),
    })
}

#[cfg(test)]
#[path = "../tests/http.rs"]
mod tests;
