//! `/recipes` shows the repository's recipes in the side pane, and `/test`
//! asks the agent to run their tests (RFC-130, boards 17 and 18).

use std::collections::BTreeSet;

use agenkitty_core::recipes::{RECIPES_FILE, RECIPES_TRUST_REQUEST, Recipes};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    text::{Line, Span},
    widgets::{ListItem, Paragraph},
};
use serde_json::json;

use super::followups::PromptDraft;
use super::picker::{Input, ListRows, Picker};
use super::plans::RecipesFile;
use super::view::{dialog, panel_at_bottom};
use super::{App, Panel, PromptSource};
use crate::surface;
use crate::text::safe_text;

const WRITE_RECIPES: &str = "Write .agenkitty/recipes.toml for this repository. Find how its \
     tests run and which part each command covers, submodules included, and what it checks \
     before it ships. The test tool says how the file reads while it is missing.";

/// One thing `/test` can run.
struct Choice {
    /// What the `test` tool takes.
    scope: String,
    label: String,
    detail: String,
}

/// The list above the composer: what to test.
pub(super) struct TestPanel {
    choices: Vec<Choice>,
    pub picker: Picker,
    picked: BTreeSet<usize>,
}

impl TestPanel {
    fn new(recipes: &Recipes) -> Self {
        let mut choices = vec![Choice {
            scope: "changed".to_owned(),
            label: "changed files".to_owned(),
            detail: "the scopes your uncommitted changes touch".to_owned(),
        }];
        choices.extend(recipes.test.scopes.iter().map(|scope| Choice {
            scope: scope.name.clone(),
            label: scope.name.clone(),
            detail: scope.run.join(" · "),
        }));
        if !recipes.test.default.is_empty() {
            choices.push(Choice {
                scope: "all".to_owned(),
                label: "everything".to_owned(),
                detail: recipes.test.default.join(" · "),
            });
        }
        Self {
            choices,
            picker: Picker::default(),
            picked: BTreeSet::new(),
        }
    }

    /// The choices the filter leaves.
    fn matching(&self) -> Vec<usize> {
        let query = self.picker.query.trim().to_lowercase();
        (0..self.choices.len())
            .filter(|index| {
                let choice = &self.choices[*index];
                choice.label.to_lowercase().contains(&query)
                    || choice.detail.to_lowercase().contains(&query)
            })
            .collect()
    }

    /// The scopes to run once `⏎` is pressed, or whether to close.
    fn key(&mut self, key: KeyEvent) -> Outcome {
        let rows = self.matching();
        if key.code == KeyCode::Char(' ') && self.picker.query.is_empty() {
            if key.kind == KeyEventKind::Press
                && let Some(index) = rows.get(self.picker.selected)
                && !self.picked.remove(index)
            {
                self.picked.insert(*index);
            }
            return Outcome::Stay;
        }
        match self.picker.key(key, rows.len(), true) {
            Input::Close => Outcome::Close,
            Input::Activate(index) => {
                let picked: Vec<&str> = if self.picked.is_empty() {
                    vec![&self.choices[rows[index]].scope]
                } else {
                    self.picked
                        .iter()
                        .map(|index| self.choices[*index].scope.as_str())
                        .collect()
                };
                Outcome::Run(picked.join(", "))
            }
            _ => Outcome::Stay,
        }
    }

    pub fn render(&self, frame: &mut Frame<'_>) -> ListRows {
        let rows = self.matching();
        let height = u16::try_from(self.choices.len()).unwrap_or(u16::MAX);
        let area = panel_at_bottom(frame.area(), height.saturating_add(5));
        let inner = dialog(
            frame,
            area,
            "Test",
            "␣ Pick · ⏎ Run · Type to filter · Esc Close",
        );
        let [filter, list] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("◆ ", surface::accent()),
                Span::raw(safe_text(&self.picker.query)),
            ])),
            filter,
        );
        let room = usize::from(list.width).saturating_sub(4);
        let column = self
            .choices
            .iter()
            .map(|choice| choice.label.chars().count())
            .max()
            .unwrap_or_default()
            .min(room / 2);
        let items = rows
            .iter()
            .map(|index| {
                let choice = &self.choices[*index];
                let mark = if self.picked.contains(index) {
                    Span::styled("▪ ", surface::accent())
                } else {
                    Span::styled("· ", surface::quiet())
                };
                let label = surface::fit(&safe_text(&choice.label), column);
                ListItem::new(Line::from(vec![
                    mark,
                    Span::raw(format!("{label:column$}  ")),
                    Span::styled(
                        surface::fit(&safe_text(&choice.detail), room.saturating_sub(column + 2)),
                        surface::quiet(),
                    ),
                ]))
            })
            .collect();
        self.picker.render(frame, list, items)
    }
}

enum Outcome {
    Stay,
    Close,
    Run(String),
}

impl App<'_> {
    pub(super) fn show_recipes(&mut self) {
        let workspace = self.options.workspace.clone();
        self.plans.open_recipes(&workspace);
        let file = RecipesFile::load(&workspace);
        self.transcript.recipes_shown(file.summary());
    }

    /// `/test` lists what can run, and `/test ‹scope›` runs it.
    pub(super) async fn test_command(&mut self, args: &str) -> anyhow::Result<()> {
        if self.client.is_none() {
            self.flash("Open a session first");
            return Ok(());
        }
        let scope = args.trim();
        let file = RecipesFile::load(&self.options.workspace);
        match (&file, file.recipes()) {
            (RecipesFile::Missing, _) => {
                self.ask_agent(format!("{WRITE_RECIPES} Then run the tests."))
                    .await;
            }
            (_, None) => {
                self.flash(file.summary());
                self.plans.open_recipes(&self.options.workspace.clone());
            }
            (_, Some(recipes)) if scope.is_empty() => {
                self.panel = Panel::Test(TestPanel::new(recipes));
            }
            _ => self.ask_for_tests(scope).await,
        }
        Ok(())
    }

    pub(super) async fn test_key(&mut self, key: KeyEvent) {
        let Panel::Test(panel) = &mut self.panel else {
            return;
        };
        match panel.key(key) {
            Outcome::Stay => {}
            Outcome::Close => self.panel = Panel::Compose,
            Outcome::Run(scope) => {
                self.panel = Panel::Compose;
                self.ask_for_tests(&scope).await;
            }
        }
    }

    async fn ask_for_tests(&mut self, scope: &str) {
        let what = match scope {
            "changed" => "the changed files (scope `changed`)".to_owned(),
            "all" => "everything (scope `all`)".to_owned(),
            scope => format!("`{scope}`"),
        };
        self.ask_agent(format!("Test {what} with the test tool."))
            .await;
    }

    pub(super) async fn write_recipes(&mut self) {
        self.ask_agent(WRITE_RECIPES.to_owned()).await;
    }

    /// Send `text` as the person's message, with nothing attached.
    pub(super) async fn ask_agent(&mut self, text: String) {
        if self.request.is_some() {
            self.flash("Available when the current request finishes");
            return;
        }
        let draft = PromptDraft {
            text,
            tray: super::Tray::default(),
        };
        if let Err((_, error)) = self.send_prompt(draft, PromptSource::Composer).await {
            self.report_send_error(error);
        }
    }

    /// The person closed their editor on the recipes. Ones they saved run
    /// without asking.
    pub(super) async fn recipes_edited(&mut self, before: Option<std::time::SystemTime>) {
        let path = self.options.workspace.join(RECIPES_FILE);
        self.plans.refresh_recipes(&self.options.workspace);
        let saved = std::fs::metadata(&path)
            .and_then(|file| file.modified())
            .ok();
        if saved.is_none() || saved == before {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        if let Err(error) = agenkitty_core::recipes::parse(&text) {
            self.flash(error.to_string());
        }
        if let Some(client) = self.client.as_mut()
            && let Err(error) = client
                .plan_run(RECIPES_TRUST_REQUEST, json!({"text": text}))
                .await
        {
            self.flash(format!("Saved, but Snout didn't hear of it: {error}"));
        }
    }
}

#[cfg(test)]
#[path = "testing_tests.rs"]
mod tests;
