use crate::{Error, Result, reflection::Object, validate_id};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The immutable starting description of one persona.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    pub name: String,
    pub profile: String,
    /// Fixed beliefs always included in the response context.
    pub beliefs: Vec<String>,
    /// Initially established beliefs that counterevidence can withhold from context.
    #[serde(default)]
    pub revisable_beliefs: Vec<String>,
    #[serde(default, deserialize_with = "object_list")]
    pub traits: Vec<SeedTrait>,
    #[serde(default, deserialize_with = "object_list")]
    pub values: Vec<SeedValue>,
    /// Number of levels experience can move a value from its seed level (0..=2).
    #[serde(default = "default_value_shift_steps")]
    pub value_shift_steps: u8,
    #[serde(default, deserialize_with = "crate::learning::unique_json")]
    pub voice: serde_json::Value,
}

fn object_list<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    let items = Vec::<Object<T>>::deserialize(deserializer)?;
    Ok(items.into_iter().map(|Object(item)| item).collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedTrait {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub baseline: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedValue {
    pub id: String,
    pub statement: String,
    pub rigidity: Rigidity,
    pub priority: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rigidity {
    HardBoundary,
    CoreValue,
    Preference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelLabel {
    VeryLow,
    Low,
    Neutral,
    High,
    VeryHigh,
}

impl LevelLabel {
    pub(crate) fn from_score(v: f64) -> Self {
        if v < 0.2 {
            Self::VeryLow
        } else if v < 0.4 {
            Self::Low
        } else if v < 0.6 {
            Self::Neutral
        } else if v < 0.8 {
            Self::High
        } else {
            Self::VeryHigh
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextTrait {
    pub label: String,
    pub description: String,
    pub level: LevelLabel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextValue {
    pub statement: String,
    pub rigidity: Rigidity,
    pub level: LevelLabel,
}

#[derive(Serialize)]
pub(crate) struct Persona<V> {
    pub profile: String,
    pub traits: Vec<ContextTrait>,
    pub values: Vec<V>,
    pub voice: serde_json::Value,
}

fn default_value_shift_steps() -> u8 {
    1
}

impl Seed {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty()
            || crate::belief::contains_line_break(&self.name)
            || self.name.contains('\0')
            || self.name.chars().count() > 128
        {
            return Err(Error::Invalid("name"));
        }
        if self
            .beliefs
            .iter()
            .any(|statement| crate::belief::contains_line_break(statement))
        {
            return Err(Error::Invalid("beliefs"));
        }
        if self
            .revisable_beliefs
            .iter()
            .any(|statement| crate::belief::contains_line_break(statement))
        {
            return Err(Error::Invalid("revisable_beliefs"));
        }
        if self.value_shift_steps > 2 {
            return Err(Error::Invalid("value_shift_steps"));
        }
        let mut trait_ids = HashSet::new();
        for t in &self.traits {
            validate_id("traits", &t.id)?;
            if t.label.trim().is_empty()
                || !trait_ids.insert(&t.id)
                || !(0.0..=1.0).contains(&t.baseline)
            {
                return Err(Error::Invalid("traits"));
            }
        }
        let mut value_ids = HashSet::new();
        for v in &self.values {
            validate_id("values", &v.id)?;
            if v.statement.trim().is_empty()
                || !value_ids.insert(&v.id)
                || !(0.0..=1.0).contains(&v.priority)
            {
                return Err(Error::Invalid("values"));
            }
        }
        Ok(())
    }

    pub(crate) fn into_persona<V>(
        self,
        sdk: &crate::Psynive,
        map: impl FnMut(crate::ValueState) -> V,
    ) -> Result<Persona<V>> {
        let values = sdk
            .value_states(self.values.clone(), self.value_shift_steps)?
            .into_iter()
            .map(map)
            .collect();
        Ok(self.with_values(values))
    }

    fn with_values<V>(self, values: Vec<V>) -> Persona<V> {
        Persona {
            profile: self.profile,
            traits: self
                .traits
                .into_iter()
                .map(|t| ContextTrait {
                    label: t.label,
                    description: t.description,
                    level: LevelLabel::from_score(t.baseline),
                })
                .collect(),
            values,
            voice: self.voice,
        }
    }
}
