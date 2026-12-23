//! Adding and editing accounts in `/accounts`: the API, then the name and
//! endpoint, then a key that has to work there before anything is saved.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use zeroize::Zeroizing;

use super::account_panels::{Accounts, group_of, groups, key_place};
use super::picker::{Input, Picker};
use super::{App, MenuClick, Panel, PickerPanel};
use crate::accounts::{
    AccountAccess, AccountDraft, KeyCheck, KeyEntry, KeyTarget, ProviderKind, UrlCheck, check_url,
    host_of, status_text,
};
use crate::surface;
use crate::text::safe_text;
use crate::ui::{
    field::{field, secret},
    keys::Keys,
    pane::Pane,
    section::pad_between,
    table::{cell, choice},
};

const NAME_LIMIT: usize = 40;
const URL_LIMIT: usize = 2048;
/// The label column of the forms.
const LABEL: usize = 10;

/// Step 1 of adding an account: which API the endpoint speaks.
pub(super) struct AddProvider {
    pub picker: Picker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Name,
    Url,
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Endpoint,
    Key,
}

/// What stops the form from going on, shown where it applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    Name(String),
    Url(String, Option<String>),
    Key(String),
    Rejected { host: String, status: u16 },
    Unreachable(String),
    Save(String),
}

pub(super) struct AccountForm {
    pub kind: ProviderKind,
    /// The account being edited; `None` while adding one.
    pub editing: Option<usize>,
    pub name: String,
    /// The chosen preset. `kind.presets.len()` means the typed URL.
    pub endpoint: usize,
    pub url: String,
    pub field: Field,
    pub stage: Stage,
    pub key: KeyEntry,
    /// The models the endpoint listed once the key worked.
    pub checked: Option<Vec<String>>,
    pub model: usize,
    pub problem: Option<Problem>,
    pub confirm_remove: bool,
}

impl AccountForm {
    fn new(kind: ProviderKind, name: String) -> Self {
        Self {
            kind,
            editing: None,
            name,
            endpoint: 0,
            url: String::new(),
            field: Field::Name,
            stage: Stage::Endpoint,
            key: KeyEntry::new(0),
            checked: None,
            model: 0,
            problem: None,
            confirm_remove: false,
        }
    }

    fn custom(&self) -> bool {
        self.endpoint >= self.kind.presets.len()
    }

    pub fn base_url(&self) -> String {
        match self.kind.presets.get(self.endpoint) {
            Some(preset) => preset.url.clone(),
            None => self.url.trim().to_owned(),
        }
    }

    fn host(&self) -> String {
        host_of(&self.base_url()).map_or_else(|| self.base_url(), |host| safe_text(&host))
    }

    fn fields(&self) -> Vec<Field> {
        let mut fields = vec![Field::Name];
        if self.custom() {
            fields.push(Field::Url);
        }
        if self.editing.is_some() {
            fields.push(Field::Key);
        }
        fields
    }

    fn chosen_model(&self) -> Option<String> {
        self.checked.as_ref()?.get(self.model).cloned()
    }

    fn draft(&self) -> AccountDraft {
        AccountDraft {
            name: self.name.trim().to_owned(),
            kind: self.kind.id.clone(),
            base_url: self.base_url(),
            model: self.chosen_model(),
        }
    }

    /// Anything typed after a check needs a new one.
    fn changed(&mut self) {
        self.checked = None;
        self.problem = None;
        self.confirm_remove = false;
    }

    fn type_text(&mut self, text: &str) {
        match self.field {
            Field::Name => {
                for ch in text.chars().filter(|ch| !ch.is_control()) {
                    if self.name.chars().count() < NAME_LIMIT {
                        self.name.push(ch);
                    }
                }
            }
            Field::Url => {
                for ch in text.trim().chars().filter(|ch| !ch.is_whitespace()) {
                    if self.url.len() < URL_LIMIT {
                        self.url.push(ch);
                    }
                }
            }
            Field::Key => self.key.insert(text.trim()),
        }
        self.changed();
    }

    pub fn paste(&mut self, text: &str) {
        self.type_text(text);
    }
}

/// How many listed accounts speak each provider kind.
fn kind_count(app: &App<'_>, kind: &str) -> usize {
    groups(app)
        .iter()
        .filter(|group| app.options.accounts[group.account].kind == kind)
        .count()
}

fn name_taken(app: &App<'_>, name: &str, except: Option<usize>) -> bool {
    app.options
        .accounts
        .iter()
        .enumerate()
        .any(|(index, account)| {
            Some(index) != except
                && (account.listed || index == app.active)
                && account.name.trim().eq_ignore_ascii_case(name.trim())
        })
}

/// The kind's name, or the name with the first free number after it.
fn suggested_name(app: &App<'_>, kind: &ProviderKind) -> String {
    (1..)
        .map(|number| match number {
            1 => kind.name.clone(),
            number => format!("{} {number}", kind.name),
        })
        .find(|name| !name_taken(app, name, None))
        .unwrap_or_default()
}

fn label(text: &str) -> Span<'static> {
    Span::styled(cell(text, LABEL), surface::quiet())
}

fn indent() -> Span<'static> {
    Span::raw(" ".repeat(LABEL))
}

fn fault_lines(lines: &mut Vec<Line<'static>>, reason: &str, hint: Option<&str>, width: u16) {
    let room = usize::from(width).saturating_sub(LABEL + 2);
    lines.push(Line::from(vec![
        indent(),
        Span::styled("× ", surface::fault()),
        Span::styled(surface::fit(reason, room), surface::foreground()),
    ]));
    if let Some(hint) = hint {
        lines.push(Line::from(vec![
            indent(),
            Span::raw("  "),
            Span::styled(surface::fit(hint, room), surface::quiet()),
        ]));
    }
}

impl AddProvider {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> Vec<(Rect, MenuClick)> {
        let kinds = &app.options.providers;
        let width = frame.area().width.saturating_sub(4);
        let selected = self.picker.selected.min(kinds.len().saturating_sub(1));
        let summary_width = usize::from(width).saturating_sub(2 + 20 + 14).max(8);
        let mut lines = Vec::new();
        for (index, kind) in kinds.iter().enumerate() {
            let mut spans = vec![
                Span::styled(
                    cell(&safe_text(&kind.name), 20),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    surface::fit(&safe_text(&kind.summary), summary_width),
                    surface::quiet(),
                ),
            ];
            let count = kind_count(app, &kind.id);
            if count > 1 {
                let text = if count == 1 {
                    "1 account ".to_owned()
                } else {
                    format!("{count} accounts ")
                };
                pad_between(
                    &mut spans,
                    vec![Span::styled(text, surface::quiet())],
                    width.saturating_sub(2),
                );
            }
            lines.push(choice(spans, index == selected, width));
        }
        lines.push(Line::default());
        lines.push(Line::styled(
            surface::fit(
                "OpenAI-compatible covers vLLM, Ollama, LM Studio, LiteLLM and company gateways.",
                usize::from(width),
            ),
            surface::quiet(),
        ));
        let pane = Pane::new("Add an account")
            .meta_text("1 of 3 · provider")
            .subtitle("Pick the API the endpoint speaks. The same one can be added more than once.")
            .keys(Keys::new(&[("↑↓", "move"), ("⏎", "next"), ("esc", "back")]));
        let area = pane.area(frame.area(), lines.len() as u16);
        let body = pane.render(frame, area);
        frame.render_widget(Paragraph::new(lines), body);
        (0..kinds.len())
            .filter(|row| *row < usize::from(body.height))
            .map(|row| {
                (
                    Rect::new(body.x, body.y + row as u16, body.width, 1),
                    MenuClick::Picker(PickerPanel::Provider, row),
                )
            })
            .collect()
    }
}

impl AccountForm {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) {
        let width = frame.area().width.saturating_sub(4);
        let lines = match self.stage {
            Stage::Endpoint => self.endpoint_lines(app, width),
            Stage::Key => self.key_lines(width),
        };
        let name = safe_text(self.name.trim());
        let (title, meta) = match (self.editing, self.stage) {
            (Some(_), _) => (
                format!("Edit {}", safe_text(&self.original_name(app))),
                safe_text(&self.kind.name),
            ),
            (None, Stage::Endpoint) => {
                let kind = safe_text(&self.kind.name);
                let article = if kind.starts_with(['A', 'E', 'I', 'O', 'U']) {
                    "an"
                } else {
                    "a"
                };
                (
                    format!("Add {article} {kind} account"),
                    "2 of 3 · endpoint".to_owned(),
                )
            }
            (None, Stage::Key) => (format!("Add {name}"), "3 of 3 · key".to_owned()),
        };
        let keys = match (self.editing, self.stage, &self.checked) {
            (Some(_), ..) if self.confirm_remove => {
                Keys::new(&[("^D", "remove for good"), ("esc", "keep it")])
            }
            (Some(_), ..) => Keys::new(&[
                ("⏎", "save"),
                ("⇥", "next field"),
                ("^D", "remove account"),
                ("esc", "cancel"),
            ]),
            (None, Stage::Endpoint, _) => Keys::new(&[
                ("⇥", "next field"),
                ("↑↓", "endpoint"),
                ("⏎", "next"),
                ("esc", "back"),
            ]),
            (None, Stage::Key, Some(_)) => Keys::new(&[
                ("⏎", "save account"),
                ("←→", "model"),
                ("^U", "clear key"),
                ("esc", "back"),
            ]),
            (None, Stage::Key, None) => Keys::new(&[
                ("⏎", "check key"),
                ("←", "change"),
                ("^U", "clear key"),
                ("esc", "back"),
            ]),
        };
        let pane = Pane::new(title).meta_text(meta).keys(keys);
        let area = pane.area(frame.area(), lines.len() as u16);
        let body = pane.render(frame, area);
        frame.render_widget(Paragraph::new(lines), body);
    }

    fn original_name(&self, app: &App<'_>) -> String {
        self.editing
            .and_then(|index| app.options.accounts.get(index))
            .map_or_else(|| self.name.clone(), |account| account.name.clone())
    }

    fn endpoint_lines(&self, app: &App<'_>, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let field_width = usize::from(width).saturating_sub(LABEL + 40).clamp(16, 32);
        let mut name = vec![label("Name")];
        name.extend(field(&self.name, self.field == Field::Name, field_width));
        name.push(Span::styled(
            "   shown in /accounts and the status line",
            surface::quiet(),
        ));
        lines.push(Line::from(name));
        if let Some(Problem::Name(reason)) = &self.problem {
            fault_lines(&mut lines, reason, None, width);
        }
        lines.push(Line::default());
        let presets = &self.kind.presets;
        if !presets.is_empty() {
            let row_width = width.saturating_sub(LABEL as u16);
            for index in 0..=presets.len() {
                let (title, detail) = match presets.get(index) {
                    Some(preset) => (
                        safe_text(&preset.label),
                        host_of(&preset.url).map_or_else(String::new, |host| safe_text(&host)),
                    ),
                    None => (
                        "Custom URL".to_owned(),
                        "a workspace, gateway or proxy".to_owned(),
                    ),
                };
                let row = choice(
                    vec![
                        Span::styled(
                            cell(&title, 19),
                            surface::foreground().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(detail, surface::quiet()),
                    ],
                    index == self.endpoint,
                    row_width.saturating_sub(2),
                );
                let mut spans = vec![if index == 0 {
                    label("Endpoint")
                } else {
                    indent()
                }];
                // The tint covers the row, not the label column.
                spans.extend(
                    row.spans
                        .into_iter()
                        .map(|span| span.patch_style(row.style)),
                );
                lines.push(Line::from(spans));
            }
        }
        if self.custom() {
            let url_width = usize::from(width).saturating_sub(LABEL + 4).min(80);
            let mut url = vec![label("Base URL")];
            url.extend(field(&self.url, self.field == Field::Url, url_width));
            lines.push(Line::from(url));
            match (&self.problem, check_url(&self.url)) {
                (Some(Problem::Url(reason, hint)), _) => {
                    fault_lines(&mut lines, reason, hint.as_deref(), width);
                }
                (_, UrlCheck::Valid { scheme, host, path }) => {
                    let text = format!(
                        "{scheme} · host {} · path {}",
                        safe_text(&host),
                        safe_text(&path)
                    );
                    lines.push(Line::from(vec![
                        indent(),
                        Span::styled("✓ ", surface::ok()),
                        Span::styled(
                            surface::fit(&text, usize::from(width).saturating_sub(LABEL + 2)),
                            surface::quiet(),
                        ),
                    ]));
                }
                (_, UrlCheck::Invalid(reason, hint)) => {
                    fault_lines(&mut lines, &reason, hint.as_deref(), width);
                }
                (_, UrlCheck::Empty) => lines.push(Line::from(vec![
                    indent(),
                    Span::styled(
                        "The address that ends where /chat/completions would start.",
                        surface::quiet(),
                    ),
                ])),
            }
        }
        if let Some(index) = self.editing {
            lines.push(Line::default());
            lines.push(self.key_row(app, index, width));
            self.result_lines(&mut lines, width);
            lines.push(Line::default());
            lines.push(Line::styled(
                "Saving lists the models at the new endpoint before anything changes.",
                surface::quiet(),
            ));
        } else {
            lines.push(Line::default());
            lines.push(Line::styled(
                "Nothing is saved until the key works against this endpoint.",
                surface::quiet(),
            ));
        }
        lines
    }

    /// The edit form's key row: what is saved, or the new key as dots.
    fn key_row(&self, app: &App<'_>, index: usize, width: u16) -> Line<'static> {
        let focused = self.field == Field::Key;
        let count = self.key.char_count();
        let mut spans = vec![label("Key")];
        if focused || count > 0 {
            let cells = usize::from(width).saturating_sub(LABEL + 20).clamp(8, 40);
            spans.extend(secret(count, focused, cells));
            spans.push(Span::styled(
                format!("   {count} character{}", if count == 1 { "" } else { "s" }),
                surface::quiet(),
            ));
            return Line::from(spans);
        }
        let (text, hint) = match app.options.accounts[index].access {
            AccountAccess::NoKeyRequired => (
                "none · this server did not ask for one".to_owned(),
                "add a key",
            ),
            AccountAccess::Keyring => (format!("saved in {}", key_place(app)), "replace"),
            _ => ("none saved".to_owned(), "add a key"),
        };
        spans.push(Span::styled(text, surface::foreground()));
        pad_between(
            &mut spans,
            Keys::new(&[("⇥", hint)]).line().spans,
            width.saturating_sub(1),
        );
        Line::from(spans)
    }

    fn key_lines(&self, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        let mut account = vec![
            label("Account"),
            Span::styled(
                safe_text(self.name.trim()),
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" · {}", self.host()), surface::quiet()),
        ];
        if self.checked.is_none() {
            pad_between(
                &mut account,
                Keys::new(&[("←", "change")]).line().spans,
                width.saturating_sub(1),
            );
        }
        lines.push(Line::from(account));
        lines.push(Line::default());
        let count = self.key.char_count();
        let cells = usize::from(width).saturating_sub(LABEL + 20).clamp(8, 40);
        let mut key = vec![label("Key")];
        key.extend(secret(count, true, cells));
        key.push(Span::styled(
            format!("   {count} character{}", if count == 1 { "" } else { "s" }),
            surface::quiet(),
        ));
        lines.push(Line::from(key));
        let help = if self.kind.key_optional {
            "Leave it empty if the server does not ask for a key.".to_owned()
        } else {
            self.kind.key_help.clone().unwrap_or_else(|| {
                "Paste the key. Snout shows how long it is, never what it says.".to_owned()
            })
        };
        lines.push(Line::from(vec![
            indent(),
            Span::styled(
                surface::fit(&help, usize::from(width).saturating_sub(LABEL)),
                surface::quiet(),
            ),
        ]));
        self.result_lines(&mut lines, width);
        if self.problem.is_some() {
            return lines;
        }
        lines.push(Line::default());
        lines.push(Line::from(vec![
            indent(),
            Span::styled(
                if count == 0 && self.kind.key_optional {
                    "No key is sent to this endpoint."
                } else {
                    "Saved in the system keyring for this account only."
                },
                surface::quiet(),
            ),
        ]));
        lines
    }

    /// The check's outcome: the listed models and the chosen one, or why the
    /// key or endpoint did not work.
    fn result_lines(&self, lines: &mut Vec<Line<'static>>, width: u16) {
        let host = self.host();
        if let Some(models) = &self.checked {
            lines.push(Line::default());
            let count = match models.len() {
                0 => String::new(),
                1 => "   1 model".to_owned(),
                count => format!("   {count} models"),
            };
            let verb = if self.key.char_count() > 0 || self.editing.is_some() {
                "accepted the key"
            } else {
                "answered without a key"
            };
            lines.push(Line::from(vec![
                Span::styled("✓ ", surface::ok()),
                Span::styled(
                    format!("{host} {verb}"),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
                Span::styled(count, surface::quiet()),
            ]));
            if let Some(model) = models.get(self.model) {
                let mut row = vec![
                    label("Model"),
                    Span::styled("‹ ", surface::accent()),
                    Span::styled(
                        safe_text(model),
                        surface::foreground().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(" ›", surface::accent()),
                    Span::styled(
                        format!(
                            "   default for this account · {} of {}",
                            self.model + 1,
                            models.len()
                        ),
                        surface::quiet(),
                    ),
                ];
                if self.editing.is_none() {
                    pad_between(
                        &mut row,
                        Keys::new(&[("←→", "choose")]).line().spans,
                        width.saturating_sub(1),
                    );
                }
                lines.push(Line::from(row));
            }
            return;
        }
        let (reason, hint) = match &self.problem {
            Some(Problem::Key(reason)) => (reason.clone(), None),
            Some(Problem::Rejected { host, status }) => (
                format!("{host} rejected this key   {}", status_text(*status)),
                Some("Check that the key was made for this endpoint and is still active."),
            ),
            Some(Problem::Unreachable(host)) => (
                format!("Could not list models at {host}. Nothing was saved."),
                Some("Check the URL and that the server is running."),
            ),
            Some(Problem::Save(reason)) => (reason.clone(), None),
            _ => return,
        };
        lines.push(Line::default());
        let room = usize::from(width).saturating_sub(2);
        lines.push(Line::from(vec![
            Span::styled("× ", surface::fault()),
            Span::styled(
                surface::fit(&reason, room),
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
        ]));
        if let Some(hint) = hint {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(surface::fit(hint, room), surface::quiet()),
            ]));
        }
    }
}

impl App<'_> {
    pub(super) fn open_add_account(&mut self) {
        if !self.can_add_accounts() {
            self.flash("This Snout cannot save accounts");
            return;
        }
        self.panel = Panel::AddAccount(AddProvider {
            picker: Picker::default(),
        });
    }

    pub(super) fn open_edit_account(&mut self, account: usize) {
        let details = &self.options.accounts[account];
        if !details.saved {
            let reason = match details.access {
                AccountAccess::Environment => format!(
                    "{} comes from {}. Change it there, or add an account with a",
                    details.name,
                    details.key_variable.as_deref().unwrap_or("the environment")
                ),
                _ => format!("{} is built in. Add an account to use a", details.name),
            };
            self.flash(format!("{reason}nother endpoint"));
            return;
        }
        let Some(kind) = self
            .options
            .providers
            .iter()
            .find(|kind| kind.id == details.kind)
            .cloned()
        else {
            self.flash("Snout no longer offers this account's provider");
            return;
        };
        let url = details.base_url.clone().unwrap_or_default();
        let mut form = AccountForm::new(kind, details.name.clone());
        form.editing = Some(account);
        form.endpoint = form
            .kind
            .presets
            .iter()
            .position(|preset| preset.url.trim_end_matches('/') == url.trim_end_matches('/'))
            .unwrap_or(form.kind.presets.len());
        if form.custom() {
            form.url = url;
        }
        self.panel = Panel::AccountForm(Box::new(form));
    }

    fn back_to_accounts(&mut self, account: Option<usize>) {
        let groups = groups(self);
        let at = account.map_or_else(
            || self.account_cursor(),
            |account| self.account_row(group_of(&groups, account)),
        );
        self.panel = Panel::Accounts(Accounts::at(at));
    }

    pub(super) fn add_provider_key(&mut self, key: KeyEvent) {
        let count = self.options.providers.len();
        let Panel::AddAccount(panel) = &mut self.panel else {
            return;
        };
        match panel.picker.key(key, count, false) {
            Input::Close => self.back_to_accounts(None),
            Input::Activate(index) => {
                let kind = self.options.providers[index].clone();
                let name = suggested_name(self, &kind);
                self.panel = Panel::AccountForm(Box::new(AccountForm::new(kind, name)));
            }
            _ => {}
        }
    }

    pub(super) async fn account_form_key(&mut self, key: KeyEvent) -> anyhow::Result<()> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }
        let Panel::AccountForm(form) = &mut self.panel else {
            return Ok(());
        };
        if form.confirm_remove && !matches!(key.code, KeyCode::Char('d')) {
            form.confirm_remove = false;
            return Ok(());
        }
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                if form.editing.is_none() && form.stage == Stage::Key {
                    form.stage = Stage::Endpoint;
                    form.field = Field::Name;
                    form.changed();
                } else if form.editing.is_none() {
                    let at = self
                        .options
                        .providers
                        .iter()
                        .position(|kind| kind.id == form.kind.id)
                        .unwrap_or(0);
                    self.panel = Panel::AddAccount(AddProvider {
                        picker: Picker::at(at),
                    });
                } else {
                    let account = form.editing;
                    self.back_to_accounts(account);
                }
            }
            (KeyCode::Tab, _) if form.stage == Stage::Endpoint => {
                let fields = form.fields();
                let at = fields.iter().position(|field| *field == form.field);
                form.field = fields[at.map_or(0, |at| (at + 1) % fields.len())];
            }
            (KeyCode::BackTab, _) if form.stage == Stage::Endpoint => {
                let fields = form.fields();
                let at = fields.iter().position(|field| *field == form.field);
                form.field = fields[at.map_or(0, |at| (at + fields.len() - 1) % fields.len())];
            }
            (KeyCode::Up | KeyCode::Down, KeyModifiers::NONE) if form.stage == Stage::Endpoint => {
                let last = form.kind.presets.len();
                form.endpoint = if key.code == KeyCode::Up {
                    form.endpoint.saturating_sub(1)
                } else {
                    (form.endpoint + 1).min(last)
                };
                if form.custom() {
                    form.field = Field::Url;
                } else if form.field == Field::Url {
                    form.field = Field::Name;
                }
                form.changed();
            }
            (KeyCode::Left | KeyCode::Right, KeyModifiers::NONE) if form.stage == Stage::Key => {
                match &form.checked {
                    Some(models) if !models.is_empty() => {
                        form.model = if key.code == KeyCode::Left {
                            (form.model + models.len() - 1) % models.len()
                        } else {
                            (form.model + 1) % models.len()
                        };
                    }
                    None if key.code == KeyCode::Left => {
                        form.stage = Stage::Endpoint;
                        form.field = Field::Name;
                        form.problem = None;
                    }
                    _ => {}
                }
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL) if form.editing.is_some() => {
                if form.confirm_remove {
                    let account = form.editing.unwrap_or_default();
                    self.remove_account(account);
                } else if Some(self.active) == form.editing {
                    form.problem = Some(Problem::Save(
                        "Switch to another account before removing this one.".to_owned(),
                    ));
                } else {
                    form.confirm_remove = true;
                }
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                match (form.stage, form.field) {
                    (Stage::Key, _) | (_, Field::Key) => form.key.clear(),
                    (_, Field::Name) => form.name.clear(),
                    (_, Field::Url) => form.url.clear(),
                }
                form.changed();
            }
            (KeyCode::Backspace, _) => {
                match (form.stage, form.field) {
                    (Stage::Key, _) | (_, Field::Key) => form.key.backspace(),
                    (_, Field::Name) => {
                        form.name.pop();
                    }
                    (_, Field::Url) => {
                        form.url.pop();
                    }
                }
                form.changed();
            }
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                let mut buffer = Zeroizing::new([0; 4]);
                let text = ch.encode_utf8(buffer.as_mut());
                if form.stage == Stage::Key {
                    form.key.insert(text);
                    form.changed();
                } else {
                    form.type_text(text);
                }
            }
            (KeyCode::Enter, _) if key.kind == KeyEventKind::Press => self.submit_form().await?,
            _ => {}
        }
        Ok(())
    }

    /// Enter: go on to the key, check it, or save, whichever comes next.
    async fn submit_form(&mut self) -> anyhow::Result<()> {
        let Panel::AccountForm(form) = &self.panel else {
            return Ok(());
        };
        if form.stage == Stage::Endpoint {
            let problem = self.endpoint_problem(form);
            let editing = form.editing.is_some();
            let Panel::AccountForm(form) = &mut self.panel else {
                return Ok(());
            };
            form.problem = problem;
            if form.problem.is_some() {
                return Ok(());
            }
            if !editing {
                form.stage = Stage::Key;
                form.field = Field::Key;
                return Ok(());
            }
        }
        let Panel::AccountForm(form) = &self.panel else {
            return Ok(());
        };
        if form.checked.is_none() {
            self.check_form().await;
            let Panel::AccountForm(form) = &self.panel else {
                return Ok(());
            };
            // Edits save as soon as the new endpoint answers.
            if form.editing.is_none() || form.checked.is_none() {
                return Ok(());
            }
        }
        self.save_form().await;
        Ok(())
    }

    fn endpoint_problem(&self, form: &AccountForm) -> Option<Problem> {
        let name = form.name.trim();
        if name.is_empty() {
            return Some(Problem::Name("Give the account a name.".to_owned()));
        }
        if name_taken(self, name, form.editing) {
            return Some(Problem::Name(format!(
                "Another account is called {}.",
                safe_text(name)
            )));
        }
        match check_url(&form.base_url()) {
            UrlCheck::Valid { .. } => None,
            UrlCheck::Empty => Some(Problem::Url("Enter the base URL.".to_owned(), None)),
            UrlCheck::Invalid(reason, hint) => Some(Problem::Url(reason, hint)),
        }
    }

    /// Ask the endpoint for its models with the key, and keep the answer.
    async fn check_form(&mut self) {
        let Panel::AccountForm(form) = &self.panel else {
            return;
        };
        let key = form.key.secret();
        if key.is_none() && form.editing.is_none() && !form.kind.key_optional {
            if let Panel::AccountForm(form) = &mut self.panel {
                form.problem = Some(Problem::Key("Paste the key for this endpoint.".to_owned()));
            }
            return;
        }
        let target = KeyTarget {
            kind: form.kind.id.clone(),
            base_url: Some(form.base_url()),
            account: form.editing,
        };
        let current = form
            .editing
            .and_then(|index| self.options.accounts[index].models.first().cloned());
        let answer = match &self.options.check_key {
            Some(check) => check(target, key).await,
            None => KeyCheck::Accepted(Vec::new()),
        };
        let Panel::AccountForm(form) = &mut self.panel else {
            return;
        };
        let host = form.host();
        match answer {
            KeyCheck::Accepted(models) => {
                form.model = current
                    .and_then(|current| {
                        models.iter().position(|model| {
                            current == *model || current.ends_with(&format!("/{model}"))
                        })
                    })
                    .unwrap_or(0);
                form.checked = Some(models);
                form.problem = None;
            }
            KeyCheck::Rejected(status) => form.problem = Some(Problem::Rejected { host, status }),
            KeyCheck::Unchecked => form.problem = Some(Problem::Unreachable(host)),
        }
    }

    async fn save_form(&mut self) {
        let Some(store) = self.account_store else {
            return;
        };
        let Panel::AccountForm(form) = &self.panel else {
            return;
        };
        let draft = form.draft();
        let key = form.key.secret();
        let editing = form.editing;
        let saved = match editing {
            None => store.add(&draft, key.as_ref()),
            Some(index) => store.update(index, &draft, key.as_ref()),
        };
        let account = match saved {
            Ok(account) => account,
            Err(error) => {
                if let Panel::AccountForm(form) = &mut self.panel {
                    form.problem = Some(Problem::Save(error.to_string()));
                    form.checked = None;
                }
                return;
            }
        };
        let name = safe_text(&account.name);
        let index = match editing {
            None => {
                self.options.accounts.push(account);
                self.keys.push(None);
                self.options.accounts.len() - 1
            }
            Some(index) => {
                self.options.accounts[index] = account;
                if key.is_some() {
                    self.keys[index] = None;
                }
                index
            }
        };
        self.back_to_accounts(Some(index));
        if editing.is_some() && index == self.active && self.client.is_some() {
            // The open session moves to the new endpoint and keeps its history.
            let thread = self.client.as_ref().map(|client| client.session.clone());
            if self.open(index, thread.as_deref(), None).await {
                self.remember_config();
            }
        }
        self.flash(match editing {
            None => format!("Added {name}"),
            Some(_) => format!("Saved {name}"),
        });
    }

    pub(super) fn remove_account(&mut self, account: usize) {
        if account == self.active {
            self.flash("Switch to another account before removing this one");
            return;
        }
        let Some(store) = self.account_store else {
            return;
        };
        match store.remove(account) {
            Ok(()) => {
                let name = safe_text(&self.options.accounts[account].name);
                self.options.accounts[account].listed = false;
                self.keys[account] = None;
                self.back_to_accounts(None);
                self.flash(format!("Removed {name} and its key"));
            }
            Err(error) => self.flash(format!("Could not remove the account: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use snout_primitives::SecretString;

    use super::*;
    use crate::accounts::{Account, AccountStore, Preset};

    #[derive(Default)]
    struct Store {
        added: RefCell<Vec<(AccountDraft, Option<String>)>>,
        removed: RefCell<Vec<usize>>,
        selected: RefCell<Vec<usize>>,
        refuse_selection: bool,
    }

    fn saved(draft: &AccountDraft, key: bool) -> Account {
        Account {
            name: draft.name.clone(),
            kind: draft.kind.clone(),
            provider: "OpenAI-compatible".to_owned(),
            access: if key {
                AccountAccess::Keyring
            } else {
                AccountAccess::NoKeyRequired
            },
            key_variable: None,
            models: draft
                .model
                .iter()
                .map(|model| format!("compatible/{model}"))
                .collect(),
            base_url: Some(draft.base_url.clone()),
            endpoint: None,
            listed: true,
            key_help: None,
            saved: true,
        }
    }

    impl AccountStore for Store {
        fn add(&self, draft: &AccountDraft, key: Option<&SecretString>) -> anyhow::Result<Account> {
            self.added
                .borrow_mut()
                .push((draft.clone(), key.map(|key| key.expose().to_owned())));
            Ok(saved(draft, key.is_some()))
        }

        fn update(
            &self,
            _: usize,
            draft: &AccountDraft,
            key: Option<&SecretString>,
        ) -> anyhow::Result<Account> {
            Ok(saved(draft, key.is_some()))
        }

        fn remove(&self, account: usize) -> anyhow::Result<()> {
            self.removed.borrow_mut().push(account);
            Ok(())
        }

        fn select(&self, account: usize) -> anyhow::Result<()> {
            anyhow::ensure!(!self.refuse_selection, "Could not remember the account");
            self.selected.borrow_mut().push(account);
            Ok(())
        }
    }

    #[test]
    fn the_chosen_account_is_kept_for_the_next_start() {
        let store = Store::default();
        let mut app = super::super::tests::test_app_with(vec![mock(), mock()]);
        app.account_store = Some(&store);
        app.remember_account(1);
        assert_eq!(*store.selected.borrow(), [1]);
        assert!(app.notice.is_none());

        // A choice that cannot be saved is shown, not lost silently.
        let refusing = Store {
            refuse_selection: true,
            ..Store::default()
        };
        app.account_store = Some(&refusing);
        app.remember_account(0);
        let notice = app.notice.as_ref().expect("a warning");
        assert!(notice.warning);
        assert!(
            notice.text.contains("Could not remember"),
            "{}",
            notice.text
        );
    }

    fn kinds() -> Vec<ProviderKind> {
        vec![
            ProviderKind {
                id: "qwen".to_owned(),
                name: "Qwen".to_owned(),
                summary: "DashScope region or Model Studio URL".to_owned(),
                presets: vec![Preset {
                    label: "Singapore".to_owned(),
                    url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1".to_owned(),
                }],
                key_optional: false,
                key_help: None,
            },
            ProviderKind {
                id: "openai-compatible".to_owned(),
                name: "OpenAI-compatible".to_owned(),
                summary: "any server with /v1/chat/completions".to_owned(),
                presets: Vec::new(),
                key_optional: true,
                key_help: None,
            },
        ]
    }

    fn mock() -> Account {
        Account {
            name: "Mock".to_owned(),
            kind: "mock".to_owned(),
            provider: "Mock".to_owned(),
            access: AccountAccess::NoKeyRequired,
            key_variable: None,
            models: vec!["local/default".to_owned()],
            base_url: None,
            endpoint: None,
            listed: true,
            key_help: None,
            saved: false,
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    async fn type_text(app: &mut App<'_>, text: &str) {
        for ch in text.chars() {
            app.account_form_key(press(KeyCode::Char(ch)))
                .await
                .unwrap();
        }
    }

    fn form<'a>(app: &'a App<'_>) -> &'a AccountForm {
        match &app.panel {
            Panel::AccountForm(form) => form,
            _ => panic!("expected the account form"),
        }
    }

    #[tokio::test]
    async fn an_account_is_saved_only_after_its_endpoint_answers() {
        let store = Store::default();
        let mut app = super::super::tests::test_app_with(vec![mock()]);
        app.options.providers = kinds();
        app.account_store = Some(&store);
        app.options.check_key = Some(Box::new(|target, key| {
            Box::pin(async move {
                assert_eq!(target.base_url.as_deref(), Some("http://127.0.0.1:8000/v1"));
                assert!(key.is_none());
                KeyCheck::Accepted(vec!["llama".to_owned(), "qwen-coder".to_owned()])
            })
        }));
        app.open_add_account();
        app.add_provider_key(press(KeyCode::Down));
        app.add_provider_key(press(KeyCode::Enter));
        assert_eq!(form(&app).name, "OpenAI-compatible");
        assert_eq!(form(&app).field, Field::Name);

        // A name that is taken, then plain http to another machine, are refused.
        app.account_form_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        type_text(&mut app, "mock").await;
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert!(matches!(&form(&app).problem, Some(Problem::Name(_))));
        app.account_form_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        type_text(&mut app, "Local vLLM").await;
        app.account_form_key(press(KeyCode::Tab)).await.unwrap();
        assert_eq!(form(&app).field, Field::Url);
        type_text(&mut app, "http://10.0.4.12:8000/v1").await;
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert!(
            matches!(&form(&app).problem, Some(Problem::Url(reason, Some(_)))
            if reason.starts_with("Plain http"))
        );
        app.account_form_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
            .await
            .unwrap();
        type_text(&mut app, "http://127.0.0.1:8000/v1").await;
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert_eq!(form(&app).stage, Stage::Key);

        // The first Enter checks, the arrows choose a model, the second saves.
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert_eq!(form(&app).checked.as_ref().map(Vec::len), Some(2));
        assert!(store.added.borrow().is_empty());
        app.account_form_key(press(KeyCode::Right)).await.unwrap();
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        let added = store.added.borrow();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0.name, "Local vLLM");
        assert_eq!(added[0].0.model.as_deref(), Some("qwen-coder"));
        assert_eq!(added[0].1, None);
        drop(added);
        assert_eq!(app.options.accounts.len(), 2);
        assert_eq!(app.keys.len(), 2);
        let Panel::Accounts(panel) = &app.panel else {
            panic!("expected the account list");
        };
        assert_eq!(
            panel.picker.selected,
            app.account_row(group_of(&groups(&app), 1))
        );
    }

    #[tokio::test]
    async fn the_account_list_starts_with_a_row_that_adds_an_account() {
        let store = Store::default();
        let mut app = super::super::tests::test_app_with(vec![mock()]);
        app.options.providers = kinds();
        app.account_store = Some(&store);
        app.open_accounts();
        let Panel::Accounts(panel) = &app.panel else {
            panic!("expected the account list");
        };
        // The list opens on the account in use, one row below Add.
        assert_eq!(panel.picker.selected, 1);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 14)).unwrap();
        terminal
            .draw(|frame| {
                panel.render(frame, &app);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..14)
            .map(|y| (0..100).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let add = rows
            .iter()
            .position(|row| row.contains("+ Add account"))
            .expect("an Add account row");
        let ready = rows
            .iter()
            .position(|row| row.trim() == "READY")
            .expect("the ready heading");
        assert!(add < ready, "{}", rows.join("\n"));

        app.accounts_key(press(KeyCode::Up)).await.unwrap();
        // k replaces a key, and the Add row has none.
        app.accounts_key(press(KeyCode::Char('k'))).await.unwrap();
        assert!(matches!(app.panel, Panel::Accounts(_)));
        app.accounts_key(press(KeyCode::Enter)).await.unwrap();
        assert!(matches!(app.panel, Panel::AddAccount(_)));
    }

    #[tokio::test]
    async fn a_refused_key_or_silent_endpoint_saves_nothing() {
        let store = Store::default();
        let mut app = super::super::tests::test_app_with(vec![mock()]);
        app.options.providers = kinds();
        app.account_store = Some(&store);
        app.options.check_key = Some(Box::new(|_, key| {
            Box::pin(async move {
                match key {
                    Some(_) => KeyCheck::Rejected(401),
                    None => KeyCheck::Unchecked,
                }
            })
        }));
        app.open_add_account();
        app.add_provider_key(press(KeyCode::Enter));
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert_eq!(form(&app).stage, Stage::Key);
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert!(matches!(&form(&app).problem, Some(Problem::Key(_))));
        type_text(&mut app, "fixture-key").await;
        app.account_form_key(press(KeyCode::Enter)).await.unwrap();
        assert!(matches!(
            &form(&app).problem,
            Some(Problem::Rejected { status: 401, host }) if host == "dashscope-intl.aliyuncs.com"
        ));
        assert!(store.added.borrow().is_empty());
    }

    #[tokio::test]
    async fn saved_accounts_edit_and_remove_but_built_in_ones_do_not() {
        let store = Store::default();
        let mut vllm = saved(
            &AccountDraft {
                name: "Local vLLM".to_owned(),
                kind: "openai-compatible".to_owned(),
                base_url: "http://127.0.0.1:8000/v1".to_owned(),
                model: Some("llama".to_owned()),
            },
            false,
        );
        vllm.listed = true;
        let mut app = super::super::tests::test_app_with(vec![mock(), vllm]);
        app.options.providers = kinds();
        app.account_store = Some(&store);
        app.open_edit_account(0);
        assert!(!matches!(app.panel, Panel::AccountForm(_)));
        app.open_edit_account(1);
        assert_eq!(form(&app).url, "http://127.0.0.1:8000/v1");
        assert_eq!(form(&app).fields(), [Field::Name, Field::Url, Field::Key]);
        let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        app.account_form_key(ctrl_d).await.unwrap();
        assert!(form(&app).confirm_remove);
        app.account_form_key(ctrl_d).await.unwrap();
        assert_eq!(*store.removed.borrow(), [1]);
        assert!(!app.options.accounts[1].listed);
        assert!(matches!(app.panel, Panel::Accounts(_)));
    }
}
