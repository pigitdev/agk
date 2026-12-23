use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};
use zeroize::Zeroizing;

use super::notice::Notice;
use super::picker::{Input, Picker};
use super::{App, MenuClick, Panel, PickerPanel};
use crate::accounts::{AccountAccess, KeyCheck, KeyEntry, KeyError, KeyTarget, status_text};
use crate::surface;
use crate::text::safe_text;
use crate::ui::{
    keys::Keys,
    pane::Pane,
    section::{heading, pad_between},
    table::{cell, choice},
};

/// Accounts that share a name: one provider, possibly through several
/// endpoints. `account` is the one a plain Enter uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Group {
    pub members: Vec<usize>,
    pub account: usize,
    pub ready: bool,
}

/// `/accounts`, grouped into ready accounts and those that need setup.
pub(super) fn groups(app: &App<'_>) -> Vec<Group> {
    let accounts = &app.options.accounts;
    let has_key = |index: usize| {
        accounts[index].access != AccountAccess::MissingKey || app.keys[index].is_some()
    };
    let mut groups: Vec<Group> = Vec::new();
    for (index, account) in accounts.iter().enumerate() {
        if !account.listed && index != app.active {
            continue;
        }
        match groups
            .iter_mut()
            .find(|group| accounts[group.members[0]].name == account.name)
        {
            Some(group) => group.members.push(index),
            None => groups.push(Group {
                members: vec![index],
                account: index,
                ready: false,
            }),
        }
    }
    for group in &mut groups {
        group.account = if group.members.contains(&app.active) {
            app.active
        } else {
            group
                .members
                .iter()
                .copied()
                .find(|member| has_key(*member))
                .unwrap_or(group.members[0])
        };
        group.ready = has_key(group.account);
    }
    // Ready accounts first, keeping the host's order within each part.
    groups.sort_by_key(|group| !group.ready);
    groups
}

pub(super) fn group_of(groups: &[Group], account: usize) -> usize {
    groups
        .iter()
        .position(|group| group.members.contains(&account))
        .unwrap_or(0)
}

pub(super) struct Accounts {
    pub picker: Picker,
    /// The saved account `d` asked to remove, waiting for a second `d`.
    pub confirm: Option<usize>,
}

impl Accounts {
    pub fn at(index: usize) -> Self {
        Self {
            picker: Picker::at(index),
            confirm: None,
        }
    }
}

/// The region step: which of a provider's endpoints the key belongs to.
pub(super) struct Regions {
    pub picker: Picker,
    pub members: Vec<usize>,
}

fn access_label(app: &App<'_>, account: usize) -> String {
    let label = key_label(app, account);
    let details = &app.options.accounts[account];
    match &details.endpoint {
        Some(endpoint) if details.access != AccountAccess::MissingKey => {
            format!("{label} · {}", safe_text(&endpoint.region))
        }
        _ => label,
    }
}

/// Where Snout saves keys on this computer, as the person reads it.
pub(super) fn key_place(app: &App<'_>) -> String {
    app.key_file
        .clone()
        .unwrap_or_else(|| "the system keyring".to_owned())
}

/// Where the account's key comes from, for the key column.
fn key_label(app: &App<'_>, account: usize) -> String {
    let details = &app.options.accounts[account];
    if app.keys[account].is_some() && details.access == AccountAccess::MissingKey {
        return "this session".to_owned();
    }
    match details.access {
        AccountAccess::NoKeyRequired if details.saved => "no key".to_owned(),
        AccountAccess::NoKeyRequired => "built in".to_owned(),
        AccountAccess::Environment => details
            .key_variable
            .clone()
            .unwrap_or_else(|| "environment".to_owned()),
        AccountAccess::Configured => "env file".to_owned(),
        AccountAccess::Keyring if app.key_file.is_some() => "key file".to_owned(),
        AccountAccess::Keyring => "keyring".to_owned(),
        AccountAccess::Session => "this session".to_owned(),
        AccountAccess::MissingKey => "add a key".to_owned(),
    }
}

/// The host an account sends requests to.
fn endpoint_label(app: &App<'_>, account: usize) -> String {
    let details = &app.options.accounts[account];
    details
        .base_url
        .as_deref()
        .and_then(crate::accounts::host_of)
        .or_else(|| {
            details
                .endpoint
                .as_ref()
                .map(|endpoint| endpoint.host.clone())
        })
        .map_or_else(|| "—".to_owned(), |host| safe_text(&host))
}

fn model_name(app: &App<'_>, account: usize) -> String {
    let details = &app.options.accounts[account];
    let current = app
        .client
        .as_ref()
        .filter(|_| app.active == account)
        .map(|client| client.model.as_str());
    let model = current
        .or(details.models.first().map(String::as_str))
        .unwrap_or("no model");
    safe_text(super::status_line::model_alias(model))
}

impl Accounts {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> Vec<(Rect, MenuClick)> {
        let groups = groups(app);
        let ready = groups.iter().filter(|group| group.ready).count();
        let width = frame.area().width.saturating_sub(4);
        let adding = usize::from(app.can_add_accounts());
        let selected = self
            .picker
            .selected
            .min((groups.len() + adding).saturating_sub(1));
        let mut lines = Vec::new();
        let mut rows = Vec::new();
        // Wide screens show every column; narrow ones keep the name, model and key.
        let room = usize::from(width).saturating_sub(2);
        let wide = room >= 110;
        let medium = !wide && room >= 88;
        let name_width = if wide || medium { 18 } else { 14 };
        let model_width = if wide || medium {
            21
        } else {
            room.saturating_sub(48).clamp(12, 26)
        };
        if adding == 1 {
            let mut spans = vec![
                Span::styled("+ ", surface::accent()),
                Span::styled(
                    "Add account",
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
            ];
            if selected == 0 {
                let mut right = Keys::new(&[("⏎", "add")]).line().spans;
                right.push(Span::raw(" "));
                pad_between(&mut spans, right, width.saturating_sub(2));
            }
            rows.push((lines.len(), 0));
            lines.push(choice(spans, selected == 0, width));
        }
        for (index, group) in groups.iter().enumerate() {
            let row = index + adding;
            if index == 0 || groups[index - 1].ready != group.ready {
                if row > 0 {
                    lines.push(Line::default());
                }
                lines.push(heading(if group.ready { "ready" } else { "needs setup" }));
            }
            let account = group.account;
            let details = &app.options.accounts[account];
            let status = if !group.ready && group.members.len() > 1 && (wide || medium) {
                "choose a region".to_owned()
            } else if !group.ready && group.members.len() > 1 {
                "choose a region, then add a key".to_owned()
            } else if !group.ready {
                "add a key".to_owned()
            } else if wide || medium {
                key_label(app, account)
            } else {
                access_label(app, account)
            };
            let in_use = app.client.is_some() && app.active == account;
            // Each column keeps one blank cell before the next.
            let column = |text: &str, cells: usize| format!("{} ", cell(text, cells - 1));
            let mut spans = vec![Span::styled(
                column(&safe_text(&details.name), name_width),
                surface::foreground().add_modifier(Modifier::BOLD),
            )];
            if wide {
                spans.push(Span::styled(
                    column(&safe_text(&details.provider), 19),
                    surface::quiet(),
                ));
            }
            if wide || medium {
                spans.push(Span::styled(
                    column(&endpoint_label(app, account), 30),
                    surface::quiet(),
                ));
            }
            spans.extend([
                Span::styled(
                    column(&model_name(app, account), model_width),
                    surface::foreground(),
                ),
                Span::raw(" "),
                Span::styled(status, surface::quiet()),
            ]);
            let right = if in_use {
                vec![Span::styled("✓ in use", surface::ok())]
            } else if row == selected {
                Keys::new(&[("⏎", if group.ready { "use" } else { "set up" })])
                    .line()
                    .spans
            } else {
                Vec::new()
            };
            if !right.is_empty() {
                let mut right = right;
                right.push(Span::raw(" "));
                pad_between(&mut spans, right, width.saturating_sub(2));
            }
            rows.push((lines.len(), row));
            lines.push(choice(spans, row == selected, width));
        }
        if let Some(account) = self.confirm {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("× ", surface::fault()),
                Span::styled(
                    format!(
                        "Remove {} and its saved key?",
                        safe_text(&app.options.accounts[account].name)
                    ),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
                Span::styled("   Press d again.", surface::quiet()),
            ]));
        }
        let keys = if self.confirm.is_some() {
            Keys::new(&[("d", "remove for good"), ("esc", "keep it")])
        } else if adding == 1 {
            Keys::new(&[
                ("↑↓", "move"),
                ("⏎", "use"),
                ("a", "add"),
                ("e", "edit"),
                ("k", "replace key"),
                ("d", "remove"),
                ("esc", "close"),
            ])
        } else {
            Keys::new(&[
                ("↑↓", "move"),
                ("⏎", "use or set up"),
                ("k", "replace key"),
                ("esc", "close"),
            ])
        };
        let pane = Pane::new("Accounts")
            .meta_text(match (ready, groups.len() - ready) {
                (ready, 0) => format!("{ready} ready"),
                (0, setup) => format!("{setup} to set up"),
                (ready, setup) => format!("{ready} ready · {setup} to set up"),
            })
            .keys(keys);
        let area = pane.area(frame.area(), lines.len() as u16);
        let body = pane.render(frame, area);
        let offset = lines.len().saturating_sub(usize::from(body.height));
        let offset = rows
            .iter()
            .find(|(_, index)| *index == selected)
            .map_or(0, |(line, _)| {
                line.saturating_sub(usize::from(body.height).saturating_sub(1))
            })
            .min(offset);
        frame.render_widget(Paragraph::new(lines).scroll((offset as u16, 0)), body);
        rows.into_iter()
            .filter_map(|(line, index)| {
                let y = line.checked_sub(offset)?;
                (y < usize::from(body.height)).then(|| {
                    (
                        Rect::new(body.x, body.y + y as u16, body.width, 1),
                        MenuClick::Picker(PickerPanel::Account, index),
                    )
                })
            })
            .collect()
    }
}

impl Regions {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> Vec<(Rect, MenuClick)> {
        let accounts = &app.options.accounts;
        let name = safe_text(&accounts[self.members[0]].name);
        let width = frame.area().width.saturating_sub(4);
        let selected = self
            .picker
            .selected
            .min(self.members.len().saturating_sub(1));
        let mut lines = Vec::new();
        for (index, member) in self.members.iter().enumerate() {
            let endpoint = accounts[*member].endpoint.as_ref();
            let mut spans = vec![
                Span::styled(
                    cell(
                        &endpoint.map_or_else(String::new, |e| safe_text(&e.region)),
                        18,
                    ),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    endpoint.map_or_else(String::new, |e| safe_text(&e.host)),
                    surface::quiet(),
                ),
            ];
            if accounts[*member].access != AccountAccess::MissingKey {
                pad_between(
                    &mut spans,
                    vec![Span::styled("key saved ", surface::ok())],
                    width.saturating_sub(2),
                );
            }
            lines.push(choice(spans, index == selected, width));
        }
        lines.push(Line::default());
        let variable = accounts[self.members[0]]
            .key_variable
            .as_deref()
            .and_then(|variable| variable.strip_suffix("API_KEY"))
            .map(|prefix| format!("{prefix}BASE_URL"));
        if let Some(variable) = variable {
            lines.push(Line::styled(
                format!("Skipped when {variable} or DASHSCOPE_BASE_URL is set."),
                surface::quiet(),
            ));
        }
        let pane = Pane::new(format!("Set up {name}"))
            .meta_text("1 of 2 · region")
            .subtitle("Keys only work in the region where you created them.")
            .keys(Keys::new(&[("↑↓", "move"), ("⏎", "next"), ("esc", "back")]));
        let area = pane.area(frame.area(), lines.len() as u16);
        let body = pane.render(frame, area);
        frame.render_widget(Paragraph::new(lines), body);
        (0..self.members.len())
            .filter(|row| *row < usize::from(body.height))
            .map(|row| {
                (
                    Rect::new(body.x, body.y + row as u16, body.width, 1),
                    MenuClick::Picker(PickerPanel::Region, row),
                )
            })
            .collect()
    }
}

fn siblings(app: &App<'_>, account: usize) -> Vec<usize> {
    let name = &app.options.accounts[account].name;
    app.options
        .accounts
        .iter()
        .enumerate()
        .filter(|(_, details)| details.name == *name && details.endpoint.is_some())
        .map(|(index, _)| index)
        .collect()
}

/// The key step: a field that shows dots and a count, never the characters.
pub(super) fn render_key(frame: &mut Frame<'_>, app: &App<'_>, input: &KeyEntry) {
    let account = &app.options.accounts[input.account];
    let regional = siblings(app, input.account).len() > 1;
    let width = frame.area().width.saturating_sub(4);
    let label = |text: &str| Span::styled(cell(text, 9), surface::quiet());
    let indent = Span::raw(" ".repeat(9));
    let mut lines = Vec::new();
    if let Some(endpoint) = &account.endpoint {
        let mut row = vec![
            label("Region"),
            Span::styled(
                safe_text(&endpoint.region),
                surface::foreground().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · {}", safe_text(&endpoint.host)),
                surface::quiet(),
            ),
        ];
        if regional {
            pad_between(&mut row, Keys::new(&[("←", "change")]).line().spans, width);
        }
        lines.push(Line::from(row));
        lines.push(Line::default());
    }
    let count = input.char_count();
    let cells = usize::from(width).saturating_sub(9 + 16).clamp(8, 40);
    let mut row = vec![label("Key")];
    row.extend(crate::ui::field::secret(count, true, cells));
    row.push(Span::styled(
        format!("   {count} character{}", if count == 1 { "" } else { "s" }),
        surface::quiet(),
    ));
    lines.push(Line::from(row));
    match &input.error {
        None => {
            let help = account.key_help.clone().unwrap_or_else(|| {
                "Paste the key. Snout shows how long it is, never what it says.".to_owned()
            });
            lines.push(Line::from(vec![
                indent.clone(),
                Span::styled(
                    surface::fit(&help, usize::from(width) - 9),
                    surface::quiet(),
                ),
            ]));
        }
        Some(KeyError::Rejected(status)) => {
            let host = account.endpoint.as_ref().map_or_else(
                || safe_text(&account.name),
                |endpoint| safe_text(&endpoint.host),
            );
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("× ", surface::fault()),
                Span::styled(
                    format!("{host} rejected this key"),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("   {}", status_text(*status)), surface::quiet()),
            ]));
            let others: Vec<String> = siblings(app, input.account)
                .into_iter()
                .filter(|other| *other != input.account)
                .filter_map(|other| app.options.accounts[other].endpoint.as_ref())
                .map(|endpoint| {
                    let region = safe_text(&endpoint.region);
                    region
                        .split_once(" (")
                        .map_or(region.clone(), |(_, place)| {
                            place.trim_end_matches(')').to_owned()
                        })
                })
                .collect();
            let hint = if others.is_empty() {
                "Check that the whole key was pasted and that it is still active.".to_owned()
            } else {
                format!(
                    "Keys only work in their own region. If you made it in {}, press ← to switch.",
                    others.join(" or ")
                )
            };
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    surface::fit(&hint, usize::from(width) - 2),
                    surface::quiet(),
                ),
            ]));
        }
        Some(KeyError::Failed(message)) => {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::styled("× ", surface::fault()),
                Span::styled(
                    surface::fit(&safe_text(message), usize::from(width) - 2),
                    surface::foreground(),
                ),
            ]));
        }
    }
    if input.error.is_none() {
        lines.push(Line::default());
        let storage = if app.save_key.is_some() {
            let place = if account.endpoint.is_some() {
                " for this region"
            } else {
                ""
            };
            let saved = match &app.key_file {
                Some(path) => format!("Saved in {path}{place}, as this computer has no keyring"),
                None => format!("Saved in the system keyring{place}"),
            };
            match &account.key_variable {
                Some(variable) => format!("{saved}. {variable} wins when it is set."),
                None => format!("{saved}."),
            }
        } else {
            "Held in memory until Snout exits.".to_owned()
        };
        lines.push(Line::from(vec![
            indent,
            Span::styled(
                surface::fit(&storage, usize::from(width) - 9),
                surface::quiet(),
            ),
        ]));
    }
    let mut keys: Vec<(&str, &str)> = vec![(
        "⏎",
        if input.error.is_some() {
            "try again"
        } else {
            "connect"
        },
    )];
    if regional {
        keys.push(("←", "region"));
    }
    keys.extend([("^U", "clear"), ("esc", "cancel")]);
    let pane = Pane::new(format!("Set up {}", safe_text(&account.name)))
        .meta_text(if regional { "2 of 2 · key" } else { "key" })
        .keys(Keys::new(&keys));
    let area = pane.area(frame.area(), lines.len() as u16);
    let body = pane.render(frame, area);
    frame.render_widget(Paragraph::new(lines), body);
}

impl App<'_> {
    /// Whether `/accounts` can save new accounts, which puts its Add row first.
    pub(super) fn can_add_accounts(&self) -> bool {
        self.account_store.is_some() && !self.options.providers.is_empty()
    }

    /// The `/accounts` row of a group: one lower when the Add row comes first.
    pub(super) fn account_row(&self, group: usize) -> usize {
        group + usize::from(self.can_add_accounts())
    }

    pub(super) fn account_cursor(&self) -> usize {
        self.account_row(group_of(&groups(self), self.active))
    }

    pub(super) fn open_accounts(&mut self) {
        self.panel = Panel::Accounts(Accounts::at(self.account_cursor()));
    }

    /// Start setting up an account: its region first when it has several.
    fn set_up(&mut self, group: &Group) {
        let members: Vec<usize> = group
            .members
            .iter()
            .copied()
            .filter(|member| self.options.accounts[*member].endpoint.is_some())
            .collect();
        if members.len() > 1 {
            let at = members
                .iter()
                .position(|member| *member == group.account)
                .unwrap_or(0);
            self.panel = Panel::Region(Regions {
                picker: Picker::at(at),
                members,
            });
        } else {
            self.panel = Panel::Key(KeyEntry::new(group.account));
        }
    }

    pub(super) async fn accounts_key(&mut self, key: KeyEvent) -> anyhow::Result<()> {
        let groups = groups(self);
        let adding = usize::from(self.can_add_accounts());
        let count = groups.len() + adding;
        let Panel::Accounts(panel) = &mut self.panel else {
            return Ok(());
        };
        let letter = match (key.code, key.kind, key.modifiers) {
            (KeyCode::Char(ch), KeyEventKind::Press, KeyModifiers::NONE) if count > 0 => Some(ch),
            _ => None,
        };
        let selected = panel.picker.selected.min(count.saturating_sub(1));
        if let Some(account) = panel.confirm.take() {
            if letter == Some('d') {
                self.remove_account(account);
            }
            return Ok(());
        }
        // The Add row, when there is one, is row 0 and has no account.
        let group_at = |row: usize| row.checked_sub(adding).and_then(|group| groups.get(group));
        let account = group_at(selected).map(|group| group.account);
        match (letter, account) {
            (Some('a'), _) => {
                self.open_add_account();
                return Ok(());
            }
            (Some('e'), Some(account)) => {
                self.open_edit_account(account);
                return Ok(());
            }
            (Some('d'), Some(account)) => {
                let details = &self.options.accounts[account];
                if !details.saved {
                    self.flash(format!(
                        "{} is built in, so it stays. Only accounts added here can be removed",
                        safe_text(&details.name)
                    ));
                } else if account == self.active {
                    self.flash("Switch to another account before removing this one");
                } else if let Panel::Accounts(panel) = &mut self.panel {
                    panel.confirm = Some(account);
                }
                return Ok(());
            }
            _ => {}
        }
        let replace = letter == Some('k');
        if replace && account.is_none() {
            return Ok(());
        }
        let Panel::Accounts(panel) = &mut self.panel else {
            return Ok(());
        };
        let input = if replace {
            Input::Activate(selected)
        } else {
            panel.picker.key(key, count, false)
        };
        match input {
            Input::Close => self.panel = Panel::Compose,
            Input::Activate(row) => {
                let Some(group) = group_at(row).cloned() else {
                    self.open_add_account();
                    return Ok(());
                };
                let details = &self.options.accounts[group.account];
                if details.saved && (replace || !group.ready) {
                    // A saved account's key is part of its form.
                    self.open_edit_account(group.account);
                    if let Panel::AccountForm(form) = &mut self.panel {
                        form.field = super::account_form::Field::Key;
                    }
                } else if details.key_variable.is_some() && (replace || !group.ready) {
                    self.set_up(&group);
                } else if !replace {
                    self.select_account(group.account).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn regions_key(&mut self, key: KeyEvent) {
        let Panel::Region(panel) = &mut self.panel else {
            return;
        };
        match panel.picker.key(key, panel.members.len(), false) {
            Input::Close => {
                let account = panel.members[0];
                let row = self.account_row(group_of(&groups(self), account));
                self.panel = Panel::Accounts(Accounts::at(row));
            }
            Input::Activate(index) => {
                self.panel = Panel::Key(KeyEntry::new(panel.members[index]));
            }
            _ => {}
        }
    }

    pub(super) async fn key_entry_key(&mut self, key: KeyEvent) -> anyhow::Result<()> {
        let Panel::Key(input) = &mut self.panel else {
            return Ok(());
        };
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                let account = input.account;
                let row = self.account_row(group_of(&groups(self), account));
                self.panel = Panel::Accounts(Accounts::at(row));
            }
            (KeyCode::Left, KeyModifiers::NONE) => {
                let account = input.account;
                let members = siblings(self, account);
                if members.len() > 1 {
                    let at = members
                        .iter()
                        .position(|member| *member == account)
                        .unwrap_or(0);
                    self.panel = Panel::Region(Regions {
                        picker: Picker::at(at),
                        members,
                    });
                }
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => input.clear(),
            (KeyCode::Backspace, _) => input.backspace(),
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                let mut buffer = Zeroizing::new([0; 4]);
                input.insert(ch.encode_utf8(buffer.as_mut()));
            }
            (KeyCode::Enter, _) if key.kind == KeyEventKind::Press => self.try_key().await?,
            _ => {}
        }
        Ok(())
    }

    /// Check the key with the provider, then connect with it. A refused key
    /// stays in the field with the reason, so it can be fixed.
    async fn try_key(&mut self) -> anyhow::Result<()> {
        let Panel::Key(input) = &self.panel else {
            return Ok(());
        };
        let account = input.account;
        let Some(key) = input.secret() else {
            return Ok(());
        };
        let details = &self.options.accounts[account];
        let target = KeyTarget {
            kind: details.kind.clone(),
            base_url: details.base_url.clone(),
            account: Some(account),
        };
        let check = match &self.options.check_key {
            Some(check) => check(target, Some(key.clone())).await,
            None => KeyCheck::Unchecked,
        };
        if let KeyCheck::Rejected(status) = check {
            if let Panel::Key(input) = &mut self.panel {
                input.error = Some(KeyError::Rejected(status));
            }
            return Ok(());
        }
        let save = matches!(check, KeyCheck::Accepted(_)) || self.options.check_key.is_none();
        let previous = self.notice.take();
        if !self.open_with_key(account, key).await {
            let message = self.notice.take().map_or_else(
                || "Snout could not connect".to_owned(),
                |notice| notice.text,
            );
            self.notice = previous;
            if let Panel::Key(input) = &mut self.panel {
                input.error = Some(KeyError::Failed(message));
            }
            return Ok(());
        }
        self.options.accounts[account].access = AccountAccess::Session;
        if !save {
            self.flash("Could not check this key, so Snout uses it for this session only");
            return Ok(());
        }
        if let (Some(save), Some(key)) = (self.save_key, self.keys[account].as_ref()) {
            match save(account, key) {
                Ok(()) => {
                    self.options.accounts[account].access = AccountAccess::Keyring;
                    let place = key_place(self);
                    self.flash(format!("Key checked and saved in {place}"));
                }
                Err(error) => {
                    self.show_notice(Notice::warning(&format!(
                        "Key kept for this Snout process only. Could not save it: {error:#}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Connect an account with a new key, keeping the open session until the
    /// new one is ready.
    async fn open_with_key(&mut self, account: usize, key: snout_primitives::SecretString) -> bool {
        let thread = self
            .options
            .thread
            .clone()
            .filter(|_| self.active == account);
        if !self.open(account, thread.as_deref(), Some(key)).await {
            return false;
        }
        self.remember_config();
        self.remember_account(account);
        true
    }
}

#[cfg(test)]
mod tests {
    use crate::accounts::{Account, Endpoint};

    use super::*;

    fn account(name: &str, access: AccountAccess, region: Option<&str>) -> Account {
        Account {
            name: name.to_owned(),
            kind: name.to_lowercase(),
            provider: name.to_owned(),
            access,
            key_variable: Some(format!("{}_API_KEY", name.to_uppercase())),
            models: vec![format!("{}/model", name.to_lowercase())],
            base_url: None,
            endpoint: region.map(|region| Endpoint {
                region: region.to_owned(),
                host: format!("{}.example", region.to_lowercase()),
            }),
            listed: name != "Mock",
            key_help: None,
            saved: false,
        }
    }

    #[test]
    fn regions_group_into_one_row_and_ready_rows_come_first() {
        let mut app = super::super::tests::test_app_with(vec![
            account("Mock", AccountAccess::NoKeyRequired, None),
            account("Qwen", AccountAccess::MissingKey, Some("Singapore")),
            account("Qwen", AccountAccess::Keyring, Some("China (Beijing)")),
            account("Qwen", AccountAccess::MissingKey, Some("US (Virginia)")),
            account("Anthropic", AccountAccess::MissingKey, None),
            account("Gemini", AccountAccess::Keyring, None),
        ]);
        app.active = 5;
        let groups = groups(&app);
        let names: Vec<_> = groups
            .iter()
            .map(|group| app.options.accounts[group.account].name.as_str())
            .collect();
        assert_eq!(names, ["Qwen", "Gemini", "Anthropic"]);
        assert_eq!(groups[0].members, [1, 2, 3]);
        assert_eq!(groups[0].account, 2);
        assert!(groups[0].ready);
        assert!(!groups[2].ready);
        assert_eq!(app.account_cursor(), 1);
        assert_eq!(access_label(&app, 2), "keyring · China (Beijing)");
        assert_eq!(siblings(&app, 1), [1, 2, 3]);

        // The mock provider shows only while it is the account in use.
        app.active = 0;
        assert_eq!(groups_names(&app)[0], "Mock");
    }

    #[test]
    fn a_computer_without_a_keyring_names_the_file_its_keys_go_to() {
        let mut app = super::super::tests::test_app_with(vec![account(
            "Gemini",
            AccountAccess::Keyring,
            None,
        )]);
        assert_eq!(access_label(&app, 0), "keyring");
        assert_eq!(key_place(&app), "the system keyring");

        app.key_file = Some("~/.config/snout/keys.toml".to_owned());
        assert_eq!(access_label(&app, 0), "key file");
        assert_eq!(key_place(&app), "~/.config/snout/keys.toml");
        assert_eq!(
            super::super::status_panel::access_label(AccountAccess::Keyring, true),
            "key file"
        );
    }

    fn groups_names(app: &App<'_>) -> Vec<String> {
        groups(app)
            .iter()
            .map(|group| app.options.accounts[group.account].name.clone())
            .collect()
    }

    #[tokio::test]
    async fn a_refused_key_stays_in_the_field_with_the_reason() {
        let mut app = super::super::tests::test_app_with(vec![
            account("Mock", AccountAccess::NoKeyRequired, None),
            account("Qwen", AccountAccess::MissingKey, Some("Singapore")),
            account("Qwen", AccountAccess::MissingKey, Some("US (Virginia)")),
        ]);
        app.options.check_key = Some(Box::new(|target, _| {
            Box::pin(async move {
                assert_eq!(target.account, Some(1));
                KeyCheck::Rejected(401)
            })
        }));
        app.open_accounts();
        app.accounts_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
            .await
            .unwrap();
        app.accounts_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(matches!(&app.panel, Panel::Region(panel) if panel.members == [1, 2]));
        app.regions_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(&app.panel, Panel::Key(input) if input.account == 1));
        for ch in "fixture".chars() {
            app.key_entry_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
                .await
                .unwrap();
        }
        app.key_entry_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
            .unwrap();
        let Panel::Key(input) = &app.panel else {
            panic!("the key panel closed");
        };
        assert_eq!(input.char_count(), 7);
        assert_eq!(input.error, Some(KeyError::Rejected(401)));
        assert_eq!(app.options.accounts[1].access, AccountAccess::MissingKey);

        // ← goes back to the region list at the chosen region; Esc returns to its row.
        app.key_entry_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(matches!(&app.panel, Panel::Region(panel) if panel.picker.selected == 0));
        app.regions_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let Panel::Accounts(panel) = &app.panel else {
            panic!("expected the account list");
        };
        assert_eq!(panel.picker.selected, group_of(&groups(&app), 1));
    }
}
