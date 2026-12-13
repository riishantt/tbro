//! Derived values that remember how they were derived (§6.1).
//!
//! Every label, intent, and classification in this browser is a guess. Recording *which*
//! signal produced the guess turns an opaque heuristic into something debuggable, and the
//! confidence number doubles as a trust signal shown beside form labels.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Where an inferred value came from, ordered roughly best-to-worst.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferenceSource {
    /// `<label for>` or a wrapping `<label>` — the author said so explicitly.
    ExplicitLabel,
    AriaLabel,
    AriaLabelledBy,
    TitleAttr,
    Placeholder,
    NameAttribute,
    /// Nearest preceding text inside the same form group.
    NearbyText,
    EnclosingHeading,
    FormAction,
    SubmitButton,
    /// schema.org microdata / JSON-LD / `OpenGraph`.
    Microdata,
    /// A structural scoring rule.
    Heuristic,
    /// Nothing better was available.
    Fallback,
}

impl InferenceSource {
    /// Prior confidence for a source, before rule-specific adjustment.
    #[must_use]
    pub const fn base_confidence(self) -> f32 {
        match self {
            Self::ExplicitLabel => 0.98,
            Self::AriaLabel => 0.95,
            Self::AriaLabelledBy => 0.93,
            Self::Microdata => 0.9,
            Self::TitleAttr => 0.8,
            Self::SubmitButton => 0.78,
            Self::Placeholder => 0.72,
            Self::EnclosingHeading => 0.6,
            Self::NearbyText => 0.55,
            Self::FormAction => 0.5,
            Self::NameAttribute => 0.4,
            Self::Heuristic => 0.5,
            Self::Fallback => 0.2,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ExplicitLabel => "<label>",
            Self::AriaLabel => "aria-label",
            Self::AriaLabelledBy => "aria-labelledby",
            Self::TitleAttr => "title",
            Self::Placeholder => "placeholder",
            Self::NameAttribute => "name",
            Self::NearbyText => "nearby text",
            Self::EnclosingHeading => "heading",
            Self::FormAction => "action URL",
            Self::SubmitButton => "submit button",
            Self::Microdata => "microdata",
            Self::Heuristic => "heuristic",
            Self::Fallback => "fallback",
        }
    }
}

/// A value plus the story of where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Inference<T> {
    pub value: T,
    pub confidence: f32,
    pub source: InferenceSource,
}

impl<T> Inference<T> {
    #[must_use]
    pub fn new(value: T, source: InferenceSource) -> Self {
        Self {
            value,
            confidence: source.base_confidence(),
            source,
        }
    }

    /// Build with an explicit confidence, clamped to `0.0..=1.0`.
    #[must_use]
    pub fn with_confidence(value: T, source: InferenceSource, confidence: f32) -> Self {
        Self {
            value,
            confidence: confidence.clamp(0.0, 1.0),
            source,
        }
    }

    #[must_use]
    pub fn fallback(value: T) -> Self {
        Self {
            value,
            confidence: 0.2,
            source: InferenceSource::Fallback,
        }
    }

    /// Scale confidence, e.g. to penalise a long or noisy candidate string.
    #[must_use]
    pub fn scaled(mut self, factor: f32) -> Self {
        self.confidence = (self.confidence * factor).clamp(0.0, 1.0);
        self
    }

    /// True when the value is weak enough that the UI should flag it.
    #[must_use]
    pub fn is_low_confidence(&self) -> bool {
        self.confidence < 0.4
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Inference<U> {
        Inference {
            value: f(self.value),
            confidence: self.confidence,
            source: self.source,
        }
    }

    #[must_use]
    pub const fn as_ref(&self) -> Inference<&T> {
        Inference {
            value: &self.value,
            confidence: self.confidence,
            source: self.source,
        }
    }

    /// Compact badge shown beside form labels, e.g. `~0.91`.
    #[must_use]
    pub fn badge(&self) -> String {
        format!("~{:.2}", self.confidence)
    }

    /// Full explanation for debug mode and the `?` key.
    #[must_use]
    pub fn explain(&self) -> String {
        format!(
            "{:.0}% confidence, from {}",
            self.confidence * 100.0,
            self.source.label()
        )
    }
}

impl<T: fmt::Display> fmt::Display for Inference<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.value)
    }
}

/// A weighted scoring accumulator used by the classifier and the placement rules.
///
/// Keeping the individual contributions lets `:filter-report` and the classification
/// debug view show *why* a page scored the way it did, which is the difference between a
/// tunable heuristic and a magic number.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScoreCard {
    pub entries: Vec<ScoreEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreEntry {
    pub feature: String,
    pub weight: f32,
}

impl ScoreCard {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, feature: impl Into<String>, weight: f32) {
        if weight != 0.0 {
            self.entries.push(ScoreEntry {
                feature: feature.into(),
                weight,
            });
        }
    }

    #[must_use]
    pub fn total(&self) -> f32 {
        self.entries.iter().map(|e| e.weight).sum()
    }

    /// Features sorted by absolute contribution, strongest first.
    #[must_use]
    pub fn ranked(&self) -> Vec<&ScoreEntry> {
        let mut v: Vec<&ScoreEntry> = self.entries.iter().collect();
        v.sort_by(|a, b| {
            b.weight
                .abs()
                .partial_cmp(&a.weight.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        v
    }
}

#[cfg(test)]
mod tests {
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
    use super::*;

    #[test]
    fn explicit_label_beats_fallback() {
        let a: Inference<String> = Inference::new("Email".into(), InferenceSource::ExplicitLabel);
        let b: Inference<String> = Inference::fallback("Text field".into());
        assert!(a.confidence > b.confidence);
        assert!(!a.is_low_confidence());
        assert!(b.is_low_confidence());
    }

    #[test]
    fn confidence_is_clamped() {
        let i = Inference::with_confidence(1u8, InferenceSource::Heuristic, 5.0);
        assert!((i.confidence - 1.0).abs() < f32::EPSILON);
        let i = Inference::with_confidence(1u8, InferenceSource::Heuristic, -3.0);
        assert!(i.confidence.abs() < f32::EPSILON);
    }

    #[test]
    fn scorecard_ranks_by_magnitude() {
        let mut s = ScoreCard::new();
        s.add("weak", 0.1);
        s.add("strong_negative", -0.9);
        s.add("medium", 0.4);
        s.add("zero_is_dropped", 0.0);
        assert_eq!(s.entries.len(), 3);
        assert_eq!(s.ranked()[0].feature, "strong_negative");
        assert!((s.total() - (-0.4)).abs() < 1e-5);
    }

    #[test]
    fn badge_is_compact() {
        let i = Inference::with_confidence((), InferenceSource::AriaLabel, 0.912);
        assert_eq!(i.badge(), "~0.91");
    }
}
