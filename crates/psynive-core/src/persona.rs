use crate::{Error, Result, validate_id};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// The immutable starting description of one persona.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    /// Single-line speaker name used to attribute replies.
    pub name: String,
    /// Description included in reply and learning context.
    pub profile: String,
    /// Optional initial guidance for replies and ordinary consolidation.
    /// May span lines, with at most 2,000 Unicode scalar values, no NUL and
    /// at least one non-whitespace character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learning_direction: Option<String>,
    /// Fixed beliefs always included in the response context.
    pub beliefs: Vec<String>,
    /// Initially established beliefs that counterevidence can withhold from context.
    #[serde(default)]
    pub revisable_beliefs: Vec<String>,
    /// Baseline characteristics in presentation order.
    #[serde(default, deserialize_with = "crate::json::object_list")]
    pub traits: Vec<SeedTrait>,
    /// Guiding principles with initial priorities.
    #[serde(default, deserialize_with = "crate::json::object_list")]
    pub values: Vec<SeedValue>,
    /// Number of levels experience can move a value from its seed level (0..=2).
    #[serde(default = "default_value_shift_steps")]
    pub value_shift_steps: u8,
    /// Host-defined speaking style passed through to reply context.
    #[serde(default, deserialize_with = "crate::json::unique_json")]
    pub voice: serde_json::Value,
}

/// A named characteristic with a normalized starting score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedTrait {
    /// Unique identifier within the seed's traits.
    pub id: String,
    /// Nonempty name shown in context.
    pub label: String,
    /// Optional explanation of how the trait manifests.
    #[serde(default)]
    pub description: String,
    /// Initial strength from zero to one, inclusive.
    pub baseline: f64,
}

/// A principle whose priority may change with experience.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedValue {
    /// Unique identifier used to attach value evidence.
    pub id: String,
    /// Nonempty description supplied to the host.
    pub statement: String,
    /// Determines whether evidence can shift priority.
    pub rigidity: Rigidity,
    /// Initial priority from zero to one, inclusive.
    pub priority: f64,
}

/// Commitment attached to a seed value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rigidity {
    /// Fixed commitment that cannot receive evidence.
    HardBoundary,
    /// Central principle eligible for evidence.
    CoreValue,
    /// Preference eligible for evidence.
    Preference,
}

/// Qualitative band of a normalized score or its adjusted priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelLabel {
    /// Lowest band, initially below 0.2.
    VeryLow,
    /// Initial scores from 0.2 up to but excluding 0.4.
    Low,
    /// Initial scores from 0.4 up to but excluding 0.6.
    Neutral,
    /// Initial scores from 0.6 up to but excluding 0.8.
    High,
    /// Highest band, initially at least 0.8.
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

/// Trait description with a qualitative strength for composing replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextTrait {
    /// Display name from the seed.
    pub label: String,
    /// Explanation supplied alongside the label.
    pub description: String,
    /// Strength derived from the baseline.
    pub level: LevelLabel,
}

/// A guiding principle as presented when composing a reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContextValue {
    /// Original wording from the seed.
    pub statement: String,
    /// Commitment attached to this principle.
    pub rigidity: Rigidity,
    /// Priority after applicable evidence shifts.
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
        if let Some(direction) = &self.learning_direction {
            crate::Psynive::validate_learning_direction(direction)?;
        }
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
