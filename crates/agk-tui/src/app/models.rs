use super::{
    picker::{Picker, render_list},
    search::Query,
    view::{dialog, message, panel_at_bottom},
};
use crate::{
    acp::Client,
    surface,
    text::{safe_text, width::display_width},
};
use ratatui::layout::Rect;
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::Style,
    text::{Line, Span},
    widgets::{ListItem, ListState, Paragraph},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::pointer::Pointer;

const RECENT_LIMIT: usize = 6;
const HISTORY_LIMIT: usize = 256;

/// Model activity observed by the terminal client after host confirmation.
#[derive(Clone, Copy)]
pub enum ModelActivity {
    Selected,
    CompletedTurn,
}

/// Per-model completed turn counts, ordered by most recent activity.
#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelHistory(Vec<ModelUse>);

#[derive(Serialize, Deserialize)]
struct ModelUse {
    model: String,
    turns: u64,
}

impl ModelHistory {
    /// Models used, the most recent first.
    pub fn recent(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|used| used.model.as_str())
    }

    pub fn record(&mut self, model: &str, activity: ModelActivity) {
        let mut used = self
            .0
            .iter()
            .position(|used| used.model == model)
            .map(|index| self.0.remove(index))
            .unwrap_or_else(|| ModelUse {
                model: model.to_owned(),
                turns: 0,
            });
        if matches!(activity, ModelActivity::CompletedTurn) {
            used.turns = used.turns.saturating_add(1);
        }
        self.0.insert(0, used);
        self.0.truncate(HISTORY_LIMIT);
    }

    fn available<'a>(
        &'a self,
        choices: &'a [ModelChoice],
    ) -> impl Iterator<Item = (&'a ModelChoice, u64)> {
        self.0.iter().filter_map(|used| {
            let choice = choices.iter().find(|choice| choice.id == used.model)?;
            Some((choice, used.turns))
        })
    }

    pub(super) fn most_used<'a>(&'a self, choices: &'a [ModelChoice]) -> Option<&'a ModelChoice> {
        self.available(choices)
            .enumerate()
            .filter(|(_, (_, turns))| *turns > 0)
            .max_by_key(|&(position, (_, turns))| (turns, std::cmp::Reverse(position)))
            .map(|(_, (choice, _))| choice)
    }
}

pub(super) struct ModelChoice {
    pub id: String,
    pub label: String,
}

impl ModelChoice {
    pub fn from_options(options: Vec<(Value, String)>) -> Vec<Self> {
        options
            .into_iter()
            .filter_map(|(value, label)| {
                Some(Self {
                    id: value.as_str()?.to_owned(),
                    label,
                })
            })
            .collect()
    }
}

pub(super) enum ModelRow<'a> {
    Choice(&'a ModelChoice),
    ShowOlder,
    Back,
}

pub(super) struct ModelPicker {
    pub picker: Picker,
    pub older: bool,
    pub row_count: usize,
    pub offset: usize,
    pub hits: Vec<(Rect, usize)>,
    pub pointer: Pointer<usize>,
}

impl ModelPicker {
    pub fn new(choices: &[ModelChoice], history: &ModelHistory, current: &str) -> Self {
        let mut picker = Self {
            picker: Picker::default(),
            older: false,
            row_count: 0,
            offset: 0,
            hits: Vec::new(),
            pointer: Pointer::default(),
        };
        picker.picker.selected = picker.default_index(choices, history, current);
        picker
    }

    pub fn advance(&mut self) {
        self.picker.selected = (self.picker.selected + 1).min(self.row_count.saturating_sub(1));
    }

    pub fn default_index(
        &self,
        choices: &[ModelChoice],
        history: &ModelHistory,
        current: &str,
    ) -> usize {
        let target = history
            .most_used(choices)
            .map_or(current, |choice| &choice.id);
        self.rows(choices, history, current)
            .iter()
            .position(|row| matches!(row, ModelRow::Choice(choice) if choice.id == target))
            .unwrap_or(0)
    }

    pub fn rows<'a>(
        &self,
        choices: &'a [ModelChoice],
        history: &'a ModelHistory,
        current: &str,
    ) -> Vec<ModelRow<'a>> {
        let query = self.picker.query.trim().to_ascii_lowercase();
        if !query.is_empty() {
            let query = Query::new(&query);
            let mut matches: Vec<_> = choices
                .iter()
                .filter_map(|choice| {
                    Some((
                        query.score(&[(&choice.id, 100), (&choice.label, 0)])?,
                        choice,
                    ))
                })
                .collect();
            matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            return matches
                .into_iter()
                .map(|(_, choice)| ModelRow::Choice(choice))
                .collect();
        }

        let mut recent: Vec<_> = history
            .available(choices)
            .map(|(choice, _)| choice)
            .take(RECENT_LIMIT)
            .collect();
        if recent.is_empty()
            && let Some(choice) = choices
                .iter()
                .find(|choice| choice.id == current)
                .or_else(|| choices.first())
        {
            recent.push(choice);
        }
        if let Some(choice) = history.most_used(choices)
            && !recent.iter().any(|recent| recent.id == choice.id)
        {
            recent.insert(0, choice);
        }
        let is_recent = |choice: &ModelChoice| recent.iter().any(|recent| recent.id == choice.id);
        if self.older {
            return choices
                .iter()
                .filter(|choice| !is_recent(choice))
                .map(ModelRow::Choice)
                .chain([ModelRow::Back])
                .collect();
        }
        if choices.iter().any(|choice| !is_recent(choice)) {
            recent
                .into_iter()
                .map(ModelRow::Choice)
                .chain([ModelRow::ShowOlder])
                .collect()
        } else {
            recent.into_iter().map(ModelRow::Choice).collect()
        }
    }
}

impl ModelPicker {
    pub fn render(
        &mut self,
        frame: &mut Frame<'_>,
        client: Option<&Client>,
        history: &ModelHistory,
    ) {
        self.hits.clear();
        let Some(client) = client else {
            message(
                frame,
                "Select model",
                "Open a session from /accounts to select a model.",
                "Esc Close",
                6,
            );
            return;
        };
        let choices = ModelChoice::from_options(client.choices("model"));
        let rows = self.rows(&choices, history, &client.model);
        let most_used = history.most_used(&choices).map(|choice| choice.id.as_str());
        self.row_count = rows.len();
        self.picker.selected = self.picker.selected.min(rows.len().saturating_sub(1));
        let height = rows.len().clamp(1, 18) as u16 + 4;
        let area = panel_at_bottom(frame.area(), height);
        let title = if self.older && self.picker.query.is_empty() {
            "Older models"
        } else {
            "Select model"
        };
        let back = if self.picker.query.is_empty() && !self.older {
            "Close"
        } else {
            "Back"
        };
        let hint = format!("↑↓ Move · Enter Select · Esc {back}");
        let inner = dialog(frame, area, title, &hint);
        let [search, results] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        let search_line = if self.picker.query.is_empty() {
            Line::styled(" Type to search all models", surface::quiet())
        } else {
            Line::from(surface::fit(
                &format!(" / {}", self.picker.query),
                usize::from(search.width),
            ))
        };
        frame.render_widget(Paragraph::new(search_line), search);
        if rows.is_empty() {
            let text = if choices.is_empty() {
                " This session offers no model choices"
            } else {
                " No matching models"
            };
            frame.render_widget(Paragraph::new(text).style(surface::quiet()), results);
            return;
        }
        let matcher = Query::new(&self.picker.query);
        let items = rows
            .iter()
            .map(|row| {
                let line = match row {
                    ModelRow::Choice(choice) => {
                        let current = if choice.id == client.model {
                            "  ✓ Current"
                        } else {
                            ""
                        };
                        let popular = if Some(choice.id.as_str()) == most_used {
                            "  Most used"
                        } else {
                            ""
                        };
                        let mut features = Vec::new();
                        if let Some(details) = client.model_details(&choice.id) {
                            if let Some(context) =
                                details["contextWindow"].as_u64().filter(|size| *size > 0)
                            {
                                features
                                    .push(format!("{} ctx", super::view::compact_count(context)));
                            }
                            if details["images"] == true {
                                features.push("Images".to_owned());
                            }
                            if details["reasoning"] == true {
                                features.push("Reasoning".to_owned());
                            }
                        }
                        let features = if features.is_empty() || results.width < 36 {
                            String::new()
                        } else {
                            format!("  {}", features.join(" · "))
                        };
                        let width = usize::from(results.width)
                            .saturating_sub(
                                display_width(current)
                                    + display_width(popular)
                                    + display_width(&features)
                                    + 2,
                            )
                            .max(usize::from(results.width.min(12)));
                        let label = if matcher.find(&choice.label).is_none()
                            && matcher.find(&choice.id).is_some()
                        {
                            &choice.id
                        } else {
                            &choice.label
                        };
                        let name = surface::fit(&safe_text(label), width);
                        let mut line = Line::from(matcher.spans(&name, Style::default()));
                        line.spans.extend([
                            Span::styled(current, surface::quiet()),
                            Span::styled(popular, surface::accent()),
                            Span::styled(features, surface::secondary()),
                        ]);
                        if let Some(description) = client.choice_description(
                            "model",
                            &serde_json::Value::String(choice.id.clone()),
                        ) {
                            let remaining =
                                usize::from(results.width).saturating_sub(line.width() + 4);
                            if remaining >= 16 {
                                line.push_span(Span::styled(
                                    format!(
                                        "  {}",
                                        surface::fit(&safe_text(description), remaining)
                                    ),
                                    surface::quiet(),
                                ));
                            }
                        }
                        line
                    }
                    ModelRow::ShowOlder => Line::styled("Show older models…", surface::accent()),
                    ModelRow::Back => Line::styled("Back to recent models", surface::accent()),
                };
                ListItem::new(line)
            })
            .collect();
        let mut state = ListState::default()
            .with_offset(self.offset)
            .with_selected(Some(self.picker.selected));
        render_list(frame, results, items, &mut state);
        self.offset = state.offset();
        for (row, index) in (self.offset..self.row_count)
            .take(results.height as usize)
            .enumerate()
        {
            let hit = Rect::new(results.x, results.y + row as u16, results.width, 1);
            self.hits.push((hit, index));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(count: usize) -> Vec<ModelChoice> {
        (0..count)
            .map(|index| ModelChoice {
                id: format!("fixture/model-{index}"),
                label: format!("Model {index}"),
            })
            .collect()
    }

    #[test]
    fn pins_the_most_used_model_when_it_is_older_than_the_six_recents() {
        let choices = catalog(9);
        let mut history = ModelHistory::default();
        for _ in 0..2 {
            history.record(&choices[0].id, ModelActivity::CompletedTurn);
        }
        for choice in &choices[1..8] {
            history.record(&choice.id, ModelActivity::Selected);
        }
        let current = &choices[7].id;
        let mut picker = ModelPicker::new(&choices, &history, current);
        let recent = picker.rows(&choices, &history, current);
        assert_eq!(picker.picker.selected, 0);
        assert!(matches!(recent.last(), Some(ModelRow::ShowOlder)));
        let ids: Vec<_> = recent
            .iter()
            .filter_map(|row| match row {
                ModelRow::Choice(choice) => Some(choice.id.as_str()),
                _ => None,
            })
            .collect();
        let expected: Vec<_> = std::iter::once(0)
            .chain((2..8).rev())
            .map(|i| choices[i].id.as_str())
            .collect();
        assert_eq!(ids, expected);

        picker.older = true;
        let older = picker.rows(&choices, &history, current);
        assert!(
            matches!(&older[..], [ModelRow::Choice(first), ModelRow::Choice(second), ModelRow::Back]
            if first.id == choices[1].id && second.id == choices[8].id)
        );
        picker.picker.query = "model-7".to_owned();
        assert!(
            matches!(&picker.rows(&choices, &history, current)[..], [ModelRow::Choice(choice)]
            if choice.id == *current)
        );
    }

    #[test]
    fn focus_uses_completed_turns_and_falls_back_to_the_current_available_model() {
        let choices = catalog(3);
        let mut history = ModelHistory::default();
        history.record(&choices[1].id, ModelActivity::CompletedTurn);
        history.record(&choices[2].id, ModelActivity::Selected);
        history.record("removed/model", ModelActivity::CompletedTurn);
        let current = &choices[2].id;
        assert_eq!(
            ModelPicker::new(&choices, &history, current)
                .picker
                .selected,
            1
        );
        let picker = ModelPicker::new(&choices, &ModelHistory::default(), current);
        assert_eq!(picker.picker.selected, 0);
        assert!(
            matches!(picker.rows(&choices, &ModelHistory::default(), current).first(),
            Some(ModelRow::Choice(choice)) if choice.id == *current)
        );
    }
}
