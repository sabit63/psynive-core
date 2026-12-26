use crate::{Embedder, Error, HttpReflectionGenerator, Result, json::Object};
use memnive_core::{ApiKey, GenerationModel, HttpEmbedder, HttpEndpoint, HttpGenerator};
use serde::{Deserialize, Serialize};

/// Optional configuration for each independent learning stage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelSettings {
    /// Embedding service and permitted material.
    pub vector: Option<VectorSettings>,
    /// Generator used to review partner utterances.
    pub reflection: Option<GeneratorSettings>,
    /// Generator used to reconcile established beliefs.
    pub consolidation: Option<GeneratorSettings>,
    /// Generator used to extract searchable knowledge.
    pub knowledge: Option<KnowledgeSettings>,
}

/// Controls which originals may be sent for embedding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VectorMaterials {
    /// Include conversation memories from the selected partner.
    pub conversation: bool,
    /// Include background material in eligible scopes.
    pub background: bool,
}

/// HTTP embedding endpoint, batch limits and retrieval policy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VectorSettings {
    /// Whether to construct the embedding client.
    pub enabled: bool,
    /// URL of the embedding endpoint.
    pub url: String,
    /// Model identifier sent to the endpoint.
    pub model: String,
    /// Name passed to the credential resolver, or `None` for anonymous requests.
    pub api_key_env: Option<String>,
    /// Expected number of components per vector.
    pub dimensions: u32,
    /// Character limit for each embedding input.
    pub max_chars: u32,
    /// Request timeout in seconds, defaulting to 30.
    #[serde(default = "vector_timeout")]
    pub timeout_secs: u32,
    /// Maximum texts per call, from 1 through 64.
    #[serde(default = "batch_size")]
    pub texts_per_call: u32,
    /// Optional lower bound for similarity, from zero to one.
    #[serde(default)]
    pub min_similarity: Option<f64>,
    /// Sources eligible for vector processing.
    #[serde(deserialize_with = "vector_materials")]
    pub materials: VectorMaterials,
}

fn vector_materials<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<VectorMaterials, D::Error> {
    let Object(materials) = Object::deserialize(deserializer)?;
    Ok(materials)
}

fn vector_timeout() -> u32 {
    30
}
fn batch_size() -> u32 {
    memnive_core::VectorPolicy::default().texts_per_call
}

/// Wire format for reflection and consolidation requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum GeneratorProvider {
    /// Anthropic Messages protocol.
    Anthropic,
    /// `OpenAI` Chat Completions protocol.
    OpenAi,
}

/// Provider and request limits for one generation stage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeneratorSettings {
    /// Whether to resolve credentials and construct a generator.
    pub enabled: bool,
    /// Selects the request and response formats.
    pub provider: GeneratorProvider,
    /// Provider-specific model identifier.
    pub model: String,
    /// Credential name passed to the key resolver.
    pub api_key_env: String,
    /// Optional override for the provider endpoint.
    pub base_url: Option<String>,
    /// Optional reasoning effort requested from the provider.
    pub effort: Option<String>,
    /// Maximum duration of a request in seconds.
    pub timeout_secs: u32,
    /// Maximum prepared input size in bytes.
    pub input_limit_bytes: u32,
}

/// Model selection for knowledge extraction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSettings {
    /// Whether to build a knowledge generator.
    pub enabled: bool,
    /// Identifier of a supported generation model.
    pub model: String,
    /// Credential name override. Omit to use the model default.
    pub api_key_env: Option<String>,
}

/// One embedding capability, including what may be sent for storage.
#[derive(Clone, Copy)]
pub struct Embedding<'a> {
    /// Client borrowed for embedding requests.
    pub embedder: &'a dyn Embedder,
    /// Sources permitted when computing stored vectors.
    pub materials: VectorMaterials,
    /// Upper bound on texts in one embedding batch.
    pub texts_per_call: u32,
    /// Default similarity threshold for retrieval.
    pub min_similarity: Option<f64>,
}

/// Owned client and policy ready to lend to retrieval or vector jobs.
pub struct HttpEmbedding {
    pub(crate) timeout_secs: u32,
    embedder: HttpEmbedder,
    materials: VectorMaterials,
    texts_per_call: u32,
    min_similarity: Option<f64>,
}

impl HttpEmbedding {
    /// Borrows the configured client together with its material and batch limits.
    pub fn as_embedding(&self) -> Embedding<'_> {
        Embedding {
            embedder: &self.embedder,
            materials: self.materials,
            texts_per_call: self.texts_per_call,
            min_similarity: self.min_similarity,
        }
    }
}

fn resolve(name: &str, key: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    if name.trim().is_empty() || name.contains(['=', '\0']) {
        return Err(Error::Invalid("api_key_env"));
    }
    key(name)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(Error::Invalid("API key"))
}

impl VectorSettings {
    /// Builds a client using `key` for named credentials. Returns `None` when disabled.
    ///
    /// # Errors
    /// Fails for invalid endpoint settings, dimensions, limits or credentials.
    pub fn build(&self, key: &dyn Fn(&str) -> Option<String>) -> Result<Option<HttpEmbedding>> {
        if !self.enabled {
            return Ok(None);
        }
        if self
            .min_similarity
            .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
        {
            return Err(Error::Invalid("min_similarity"));
        }
        if !(1..=64).contains(&self.texts_per_call) {
            return Err(Error::Invalid("texts_per_call"));
        }
        let auth = self
            .api_key_env
            .as_deref()
            .map(|name| ApiKey::new(resolve(name, key)?).map_err(Error::from))
            .transpose()?;
        let endpoint = HttpEndpoint::new(&self.url, &self.model, auth, self.timeout_secs)?;
        Ok(Some(HttpEmbedding {
            timeout_secs: self.timeout_secs,
            embedder: HttpEmbedder::new(endpoint, self.dimensions, self.max_chars)?,
            materials: self.materials,
            texts_per_call: self.texts_per_call,
            min_similarity: self.min_similarity,
        }))
    }
}

impl GeneratorSettings {
    /// Builds the selected generator, skipping key lookup when disabled and returning `None`.
    ///
    /// # Errors
    /// Fails if credentials or provider settings are invalid.
    pub fn build(
        &self,
        key: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<HttpReflectionGenerator>> {
        if !self.enabled {
            return Ok(None);
        }
        HttpReflectionGenerator::new(self, resolve(&self.api_key_env, key)?).map(Some)
    }
}

impl KnowledgeSettings {
    /// Resolves the configured model and key, returning `None` when disabled.
    ///
    /// # Errors
    /// Fails for unsupported models or missing or invalid credentials.
    pub fn build(&self, key: &dyn Fn(&str) -> Option<String>) -> Result<Option<HttpGenerator>> {
        if !self.enabled {
            return Ok(None);
        }
        let model = [GenerationModel::Gpt6Luna, GenerationModel::ClaudeHaiku55]
            .into_iter()
            .find(|m| m.model_id() == self.model)
            .ok_or(Error::Invalid("knowledge model"))?;
        let name = self
            .api_key_env
            .as_deref()
            .unwrap_or_else(|| model.default_api_key_env());
        Ok(Some(HttpGenerator::new(
            model,
            ApiKey::new(resolve(name, key)?)?,
        )))
    }
}
