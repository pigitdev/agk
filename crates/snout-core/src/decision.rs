//! Typed, closed-set questions about shared evidence.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{AgenkitError, AgenkitResult, Content, ContentPart, ModelRef, Usage};

/// Shared evidence and the closed-set questions to evaluate against it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionRequest {
    pub model: ModelRef,
    pub input: Content,
    pub questions: Vec<DecisionQuestion>,
}

impl DecisionRequest {
    pub fn validate(&self) -> AgenkitResult<()> {
        if self.input.is_empty() || self.questions.is_empty() {
            return Err(AgenkitError::config("a decision needs input and questions"));
        }
        for part in &self.input.parts {
            match part {
                ContentPart::Thinking { .. } => {
                    return Err(AgenkitError::config(
                        "decisions cannot send internal reasoning",
                    ));
                }
                ContentPart::Media(media) => match (&media.url, &media.data_base64) {
                    (Some(source), None) | (None, Some(source)) if !source.is_empty() => {}
                    _ => {
                        return Err(AgenkitError::config(
                            "decision media needs one URL or inline payload",
                        ));
                    }
                },
                _ => {}
            }
        }
        let mut names = HashSet::new();
        for question in &self.questions {
            if question.name.trim().is_empty()
                || question.instructions.trim().is_empty()
                || !names.insert(&question.name)
            {
                return Err(AgenkitError::config(
                    "decision questions need unique names and instructions",
                ));
            }
            match &question.kind {
                DecisionQuestionKind::Choice { choices } => {
                    let mut values = HashSet::new();
                    if !(2..=255).contains(&choices.len())
                        || choices.iter().any(|choice| {
                            choice.value.trim().is_empty()
                                || choice.description.trim().is_empty()
                                || !values.insert(&choice.value)
                        })
                    {
                        return Err(AgenkitError::config(
                            "a choice needs 2 to 255 distinct, described values",
                        ));
                    }
                }
                DecisionQuestionKind::Score { levels }
                    if !(2..=255).contains(&levels.len())
                        || levels.iter().any(|level| level.trim().is_empty()) =>
                {
                    return Err(AgenkitError::config(
                        "a score needs 2 to 255 described levels",
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionQuestion {
    pub name: String,
    pub instructions: String,
    #[serde(flatten)]
    pub kind: DecisionQuestionKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionQuestionKind {
    Predicate,
    Choice {
        choices: Vec<DecisionChoice>,
    },
    /// Rubric levels ordered from index zero.
    Score {
        levels: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionChoice {
    pub value: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionResponse {
    pub answers: BTreeMap<String, DecisionAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DecisionAnswer {
    Predicate {
        probability: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Choice {
        choice: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probabilities: Option<BTreeMap<String, f64>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Score {
        score: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probabilities: Option<BTreeMap<usize, f64>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confidence: Option<f64>,
    },
    Refusal,
}

impl DecisionResponse {
    /// Check provider answers against the original questions before exposing them.
    pub fn validate(&self, questions: &[DecisionQuestion]) -> AgenkitResult<()> {
        if self.answers.len() != questions.len()
            || questions.iter().any(|question| {
                !self
                    .answers
                    .get(&question.name)
                    .is_some_and(|answer| answer.matches(&question.kind))
            })
        {
            return Err(AgenkitError::validation(
                "decision answers do not match the questions",
            ));
        }
        Ok(())
    }
}

impl DecisionAnswer {
    fn matches(&self, question: &DecisionQuestionKind) -> bool {
        let valid_probability = |number: f64| (0.0..=1.0).contains(&number);
        match (self, question) {
            (Self::Refusal, _) => true,
            (
                Self::Predicate {
                    probability,
                    confidence,
                },
                DecisionQuestionKind::Predicate,
            ) => valid_probability(*probability) && confidence.is_none_or(valid_probability),
            (
                Self::Choice {
                    choice,
                    probabilities,
                    confidence,
                },
                DecisionQuestionKind::Choice { choices },
            ) => {
                choices.iter().any(|option| option.value == *choice)
                    && confidence.is_none_or(valid_probability)
                    && probabilities.as_ref().is_none_or(|values| {
                        values.len() == choices.len()
                            && choices.iter().all(|option| {
                                values
                                    .get(&option.value)
                                    .copied()
                                    .is_some_and(valid_probability)
                            })
                    })
            }
            (
                Self::Score {
                    score,
                    probabilities,
                    confidence,
                },
                DecisionQuestionKind::Score { levels },
            ) => {
                (0.0..=levels.len().saturating_sub(1) as f64).contains(score)
                    && confidence.is_none_or(valid_probability)
                    && probabilities.as_ref().is_none_or(|values| {
                        values.len() == levels.len()
                            && (0..levels.len()).all(|index| {
                                values.get(&index).copied().is_some_and(valid_probability)
                            })
                    })
            }
            _ => false,
        }
    }
}
