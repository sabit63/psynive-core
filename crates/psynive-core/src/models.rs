use crate::{Embedder, Error, HttpReflectionGenerator, Result, reflection::Object};
use memnive_core::{ApiKey, GenerationModel, HttpEmbedder, HttpEndpoint, HttpGenerator};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelSettings {
    pub vector: Option<VectorSettings>,
    pub reflection: Option<GeneratorSettings>,
    pub consolidation: Option<GeneratorSettings>,
    pub knowledge: Option<KnowledgeSettings>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VectorMaterials {
    pub conversation: bool,
    pub background: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VectorSettings {
    pub enabled: bool,
    pub url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub dimensions: u32,
    pub max_chars: u32,
    #[serde(default = "vector_timeout")]
    pub timeout_secs: u32,
    #[serde(default = "batch_size")]
    pub texts_per_call: u32,
    #[serde(default)]
    pub min_similarity: Option<f64>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GeneratorProvider {
    Anthropic,
    OpenAi,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeneratorSettings {
    pub enabled: bool,
    pub provider: GeneratorProvider,
    pub model: String,
    pub api_key_env: String,
    pub base_url: Option<String>,
    pub effort: Option<String>,
    pub timeout_secs: u32,
    pub input_limit_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSettings {
    pub enabled: bool,
    pub model: String,
    pub api_key_env: Option<String>,
}

/// One embedding capability, including what may be sent for storage.
#[derive(Clone, Copy)]
pub struct Embedding<'a> {
    pub embedder: &'a dyn Embedder,
    pub materials: VectorMaterials,
    pub texts_per_call: u32,
    pub min_similarity: Option<f64>,
}

pub struct HttpEmbedding {
    pub(crate) timeout_secs: u32,
    embedder: HttpEmbedder,
    materials: VectorMaterials,
    texts_per_call: u32,
    min_similarity: Option<f64>,
}

impl HttpEmbedding {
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
