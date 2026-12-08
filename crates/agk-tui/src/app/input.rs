use std::time::Instant;

use anyhow::Result;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use serde_json::json;
use zeroize::Zeroizing;

use crate::{
    accounts::{AccountAccess, KeyEntry},
    bindings::Action,
    theme::Theme,
    transcript::pager::PagerView,
};

use super::attachments::AttachmentAction;
use super::choice_panels::{Accounts, Commands, QueueAction};
use super::permission::Decision;
use super::picker::{Input as PickerInput, Picker};
use super::sessions::SessionEdit;
use super::{
    App, MenuClick, Panel, PickerPanel, RequestKind, TranscriptClick, account_rows, confirm_quit,
};

impl App<'_> {
    pub(super) async fn event(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => return self.key(key).await,
            Event::Mouse(event) => {
                if matches!(
                    event.kind,
                    MouseEventKind::Down(_)
                        | MouseEventKind::ScrollDown
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollLeft
                        | MouseEventKind::ScrollRight
                ) {
                    self.quit_deadline = None;
                }
                return self.mouse(event).await;
            }
            Event::Resize(..) | Event::FocusLost => {
                if matches!(event, Event::FocusLost) {
                    self.focused = false;
                }
                self.quit_deadline = None;
                self.transcript_pointer.reset();
                self.menu_pointer.reset();
                if let Panel::Models(picker) = &mut self.panel {
                    picker.pointer.reset();
                }
                if let Some(permission) = self.permissions.front_mut() {
                    permission.reset_pointer();
                }
            }
            Event::FocusGained => self.focused = true,
            Event::Paste(mut text) => {
                self.quit_deadline = None;
                self.menu_pointer.reset();
                if self.permissions.is_empty() {
                    if matches!(self.panel, Panel::Compose) {
                        self.composer.explicit_paste(&text);
                        self.slash_hidden = false;
                        self.slash_selected = 0;
                    } else {
                        self.panel.paste(&text);
                    }
                }
                // The terminal library owns the initial paste string.
                // Clear the buffer before dropping it, including in non-input views.
                use zeroize::Zeroize;
                text.zeroize();
            }
            _ => {}
        }
        Ok(false)
    }

    async fn mouse(&mut self, event: MouseEvent) -> Result<bool> {
        if let Some(permission) = self.permissions.front_mut()
            && let Some(decision) = permission.mouse(event)
        {
            self.respond_to_permission(decision).await?;
            return Ok(false);
        }
        if self.permissions.is_empty()
            && let Panel::Pager { view, .. } | Panel::Help(view) = &mut self.panel
        {
            view.mouse(event);
            return Ok(false);
        }
        if self.permissions.is_empty()
            && let Panel::Models(picker) = &mut self.panel
        {
            let choice = picker.pointer.click(event, &picker.hits);
            match event.kind {
                MouseEventKind::ScrollUp => {
                    picker.picker.selected = picker.picker.selected.saturating_sub(1)
                }
                MouseEventKind::ScrollDown => picker.advance(),
                _ => {}
            }
            if let Some(index) = choice {
                self.activate_model_row(index).await?;
            }
            return Ok(false);
        }
        if self.permissions.is_empty()
            && matches!(self.panel, Panel::Compose)
            && event.kind == MouseEventKind::Down(MouseButton::Left)
            && event.modifiers.is_empty()
            && self
                .composer_area
                .contains(Position::new(event.column, event.row))
        {
            self.transcript_pointer.reset();
            self.menu_pointer.reset();
            self.transcript.clear_activity_focus();
            self.composer.click(
                usize::from(event.row - self.composer_area.y),
                usize::from(event.column - self.composer_area.x),
            );
            return Ok(false);
        }
        if self.permissions.is_empty()
            && (!matches!(self.panel, Panel::Compose)
                || self.slash_open()
                || self.mentions.query.is_some()
                || self
                    .menu_hits
                    .iter()
                    .any(|(_, hit)| matches!(hit, MenuClick::Welcome(_))))
        {
            self.transcript_pointer.reset();
            if let Some(target) = self.menu_pointer.click(event, &self.menu_hits) {
                return self.activate_menu_row(target).await;
            }
            return Ok(false);
        }
        let click = self.transcript_pointer.click(event, &self.transcript_hits);
        if self
            .transcript_area
            .contains(Position::new(event.column, event.row))
            && self.scroll.wheel(event.kind)
        {
            self.transcript.clear_activity_focus();
        }
        match click {
            Some(TranscriptClick::Tool(id)) => {
                self.scroll.pin();
                self.transcript.toggle_tool(&id);
            }
            Some(TranscriptClick::Latest) => {
                self.transcript.clear_activity_focus();
                self.scroll.latest();
            }
            None => {}
        }
        Ok(false)
    }

    async fn activate_menu_row(&mut self, target: MenuClick) -> Result<bool> {
        match (&mut self.panel, target) {
            (Panel::Compose, MenuClick::Slash(row)) => self.slash_selected = row,
            (Panel::Compose, MenuClick::Welcome(row)) => {
                self.welcome_sessions.picker.selected = row
            }
            (Panel::Compose, MenuClick::Mention(row)) => {
                self.attach_mention(row);
                return Ok(false);
            }
            (panel, MenuClick::Picker(kind, row)) => {
                let Some(picker) = panel.picker(kind) else {
                    return Ok(false);
                };
                picker.selected = row;
                if kind == PickerPanel::Queue {
                    return Ok(false);
                }
            }
            (Panel::Attach(panel), MenuClick::Attachment(row)) => {
                panel.picker.selected = row;
                return Ok(false);
            }
            _ => return Ok(false),
        }
        self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .await
    }

    async fn respond_to_permission(&mut self, decision: Decision) -> Result<()> {
        if let Some(permission) = self.permissions.pop_front()
            && let Some(client) = self.client.as_mut()
        {
            let option = permission.option(decision);
            client.respond(permission.id, option).await?;
            let status = match decision {
                Decision::Allow | Decision::AllowAlways => "in_progress",
                Decision::Deny | Decision::DenyAlways => "denied",
                Decision::Cancel => "cancelled",
            };
            self.transcript
                .update(&json!({"sessionUpdate":"tool_call_update",
                "toolCallId":permission.call,"status":status}));
        }
        Ok(())
    }

    pub(super) async fn key(&mut self, key: KeyEvent) -> Result<bool> {
        self.menu_pointer.reset();
        if let Panel::Models(picker) = &mut self.panel {
            picker.pointer.reset();
        }
        let control_c = Action::Quit.matches(key);
        if control_c && key.kind != KeyEventKind::Press {
            return Ok(false);
        }
        if !control_c {
            self.quit_deadline = None;
        }
        if let Some(permission) = self.permissions.front_mut() {
            permission.reset_pointer();
            if let Some(decision) = permission.key(key) {
                self.respond_to_permission(decision).await?;
            } else if control_c {
                self.quit_deadline = None;
                self.interrupt_turn().await?;
            }
            return Ok(false);
        }

        if let Panel::Pager { view, .. } | Panel::Help(view) = &mut self.panel {
            self.quit_deadline = None;
            if let Some(text) = view.copy(key) {
                crate::terminal::copy_transcript_selection(&text)?;
            } else if view.handle_key_event(key) {
                self.panel = Panel::Compose;
            }
            return Ok(false);
        }

        let key = if control_c {
            if matches!(self.panel, Panel::Compose) && !self.slash_open() {
                if confirm_quit(&mut self.quit_deadline, Instant::now()) {
                    return Ok(true);
                }
                self.interrupt_turn().await?;
                return Ok(false);
            }
            self.quit_deadline = None;
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        } else {
            key
        };

        if matches!(self.panel, Panel::Compose) {
            if self.mention_key(key) {
                return Ok(false);
            }
            if self.transcript.is_empty()
                && self.composer.text().is_empty()
                && !self.has_attachments()
                && self.request.is_none()
                && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter)
                && (key.code != KeyCode::Up || self.welcome_sessions.picker.selected > 0)
                && key.modifiers.is_empty()
                && let Some(client) = &self.client
            {
                let current = client.session.clone();
                let count = self
                    .menu_hits
                    .iter()
                    .filter(|(_, hit)| matches!(hit, MenuClick::Welcome(_)))
                    .count();
                if count > 0 {
                    if let PickerInput::Activate(index) =
                        self.welcome_sessions.picker.key(key, count, false)
                    {
                        let target = self
                            .welcome_sessions
                            .recent(&current)
                            .nth(index)
                            .map(|session| (session.id.clone(), session.model.clone()));
                        if let Some((id, model)) = target {
                            self.open_saved_session(&id, &model).await;
                        }
                    }
                    return Ok(false);
                }
            }
            if Action::CopyReply.matches(key) && key.kind == KeyEventKind::Press {
                let text = self.transcript.latest_response().map(str::to_owned);
                self.copy_text(text.as_deref());
                return Ok(false);
            }
            if Action::Retry.matches(key)
                && self.request.is_none()
                && self.composer.text().is_empty()
                && !self.has_attachments()
                && let Some(retry) = self.retry_prompt.take()
            {
                self.images = retry.images;
                self.files = retry.files;
                return self.submit(retry.text).await;
            }
            if self.scroll.key(key) {
                self.transcript.clear_activity_focus();
                self.transcript_pointer.reset();
                return Ok(false);
            }
            if Action::Transcript.matches(key) && key.kind == KeyEventKind::Press {
                self.panel = Panel::Pager {
                    view: PagerView::new(true),
                    diffs_only: false,
                };
                return Ok(false);
            }
            if self.transcript.activity_key(key) {
                return Ok(false);
            }
        }

        if Action::Interrupt.matches(key)
            && self.is_turn()
            && matches!(self.panel, Panel::Compose)
            && !self.slash_open()
        {
            self.interrupt_turn().await?;
            return Ok(false);
        }
        if key.code == KeyCode::Esc
            && matches!(self.panel, Panel::Compose)
            && !self.slash_open()
            && self.notice.take().is_some()
        {
            return Ok(false);
        }

        if Action::Palette.matches(key)
            && key.kind == KeyEventKind::Press
            && matches!(self.panel, Panel::Compose)
        {
            self.panel = Panel::Commands(Commands::default());
            return Ok(false);
        }
        if Action::Permissions.matches(key)
            && matches!(self.panel, Panel::Compose)
            && self.request.is_none()
            && key.kind == KeyEventKind::Press
        {
            self.cycle_permissions().await?;
            return Ok(false);
        }

        match &mut self.panel {
            Panel::Catalog(panel) => match panel.key(key) {
                (PickerInput::Close, _) => self.panel = Panel::Compose,
                (PickerInput::Activate(_), Some(instruction)) => {
                    let mut draft = self.composer.text().to_owned();
                    if !draft.is_empty() {
                        draft.push('\n');
                    }
                    draft.push_str(&instruction);
                    self.composer.replace(&draft);
                    self.panel = Panel::Compose;
                }
                _ => {}
            },
            Panel::Commands(panel) => {
                let (input, rows) = panel.key(key);
                match input {
                    PickerInput::Close => self.panel = Panel::Compose,
                    PickerInput::Activate(index) => {
                        let command = rows[index];
                        if !self.command_waits(command) {
                            self.panel = Panel::Compose;
                            return self.run_command(command, "").await;
                        }
                    }
                    _ => {}
                }
            }
            Panel::Resume(input) => match input.key(key) {
                super::text_panel::Input::Close => self.panel = Panel::Compose,
                super::text_panel::Input::Submit(thread) => {
                    self.panel = Panel::Compose;
                    self.open(self.active, Some(&thread), None).await;
                }
                super::text_panel::Input::None => {}
            },
            Panel::Sessions(panel) => {
                if let Some(edit) = &mut panel.edit {
                    let change = match edit {
                        SessionEdit::Rename { id, input } => match input.key(key) {
                            super::text_panel::Input::Close => {
                                panel.edit = None;
                                return Ok(false);
                            }
                            super::text_panel::Input::Submit(title) => {
                                Some((id.clone(), Some(title)))
                            }
                            _ => None,
                        },
                        SessionEdit::Delete { id, .. } => match key.code {
                            KeyCode::Esc => {
                                panel.edit = None;
                                return Ok(false);
                            }
                            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                                Some((id.clone(), None))
                            }
                            _ => None,
                        },
                    };
                    if let Some((id, title)) = change {
                        panel.edit = None;
                        self.edit_saved_session(&id, title.as_deref()).await?;
                    }
                    return Ok(false);
                }
                if key.code == KeyCode::PageDown
                    && self.request.is_none()
                    && let Some(cursor) = panel.next.as_deref()
                    && let Some(client) = self.client.as_mut()
                {
                    let id = client
                        .list_sessions(&self.options.workspace, Some(cursor))
                        .await?;
                    self.request = Some((id, RequestKind::SessionList));
                    return Ok(false);
                }
                let rows = panel.matching();
                let count = rows.len() + 1;
                if key.kind == KeyEventKind::Press
                    && self.request.is_none()
                    && key.modifiers.is_empty()
                    && let Some(target) = rows.get(panel.picker.selected)
                {
                    match key.code {
                        KeyCode::F(2) => {
                            panel.edit = Some(SessionEdit::Rename {
                                id: target.id.clone(),
                                input: super::text_panel::TextPanel::with_text(
                                    target.title.clone().unwrap_or_default(),
                                ),
                            });
                            return Ok(false);
                        }
                        KeyCode::Delete => {
                            if self
                                .client
                                .as_ref()
                                .is_some_and(|client| client.session == target.id)
                            {
                                self.flash("Switch away from this session before deleting it");
                            } else {
                                panel.edit = Some(SessionEdit::Delete {
                                    id: target.id.clone(),
                                    title: target
                                        .title
                                        .clone()
                                        .unwrap_or_else(|| target.id.clone()),
                                });
                            }
                            return Ok(false);
                        }
                        _ => {}
                    }
                }
                let selection = rows
                    .get(panel.picker.selected)
                    .map(|thread| (thread.id.clone(), thread.model.clone()));
                match panel.picker.key(key, count, true) {
                    PickerInput::Close => self.panel = Panel::Compose,
                    PickerInput::Activate(_) if self.request.is_none() => {
                        if let Some((id, model)) = selection {
                            self.open_saved_session(&id, &model).await;
                        } else {
                            self.panel = Panel::Resume(super::text_panel::TextPanel::default());
                        }
                    }
                    _ => {}
                }
            }
            Panel::Attach(panel) => match panel.key(key, self.images.len()) {
                AttachmentAction::Close => self.panel = Panel::Compose,
                AttachmentAction::Remove(index) => {
                    self.images.remove(index);
                }
                AttachmentAction::Add(path) if self.add_image(&path) => self.panel = Panel::Compose,
                _ => {}
            },
            Panel::Accounts(panel) => {
                let rows = account_rows(&self.options);
                let (input, enter_key) = panel.key(key, rows.len());
                match input {
                    PickerInput::Close => self.panel = Panel::Compose,
                    PickerInput::Activate(index) => {
                        let (account, model) = rows[index];
                        if self.options.accounts[account].key_variable.is_some()
                            && (enter_key
                                || (self.keys[account].is_none()
                                    && self.options.accounts[account].access
                                        == AccountAccess::MissingKey))
                        {
                            self.panel = Panel::Key(KeyEntry::new(account, model));
                        } else if !enter_key {
                            self.select_account(account, model, None).await?;
                        }
                    }
                    _ => {}
                }
            }
            Panel::Key(input) => match key.code {
                KeyCode::Esc => self.panel = Panel::Accounts(Accounts::at(self.account_cursor())),
                KeyCode::Backspace => input.backspace(),
                KeyCode::Char(ch)
                    if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
                {
                    let mut buffer = Zeroizing::new([0; 4]);
                    input.insert(ch.encode_utf8(buffer.as_mut()));
                }
                KeyCode::Enter => {
                    let cursor = self.account_cursor();
                    if let Panel::Key(input) =
                        std::mem::replace(&mut self.panel, Panel::Accounts(Accounts::at(cursor)))
                    {
                        let (account, model) = (input.account, input.model);
                        if let Some(key) = input.finish() {
                            self.select_account(account, model, Some(key)).await?;
                        }
                    }
                }
                _ => {}
            },
            Panel::Models(panel) => match panel.picker.key(key, panel.row_count, true) {
                PickerInput::Activate(index) => self.activate_model_row(index).await?,
                PickerInput::Close if !panel.picker.query.is_empty() => {
                    panel.picker = Picker::default()
                }
                PickerInput::Close if panel.older => self.open_model_picker(),
                PickerInput::Close => self.panel = Panel::Compose,
                _ => {}
            },
            Panel::Settings(panel) => {
                let Some(client) = self.client.as_mut() else {
                    self.panel = Panel::Compose;
                    return Ok(false);
                };
                let config = panel.setting.key();
                let rows = client.choices(config);
                match panel.picker.key(key, rows.len(), false) {
                    PickerInput::Close => self.panel = Panel::Compose,
                    PickerInput::Activate(index) => {
                        let id = client.configure(config, rows[index].0.clone()).await?;
                        self.request = Some((id, RequestKind::Configuration));
                        self.panel = Panel::Compose;
                    }
                    _ => {}
                }
            }
            Panel::Usage | Panel::Status => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.panel = Panel::Compose;
                }
            }
            Panel::Statusline(panel) => match panel.key(key) {
                super::workflows::StatusLineAction::Close => self.panel = Panel::Compose,
                super::workflows::StatusLineAction::Save(fields) => {
                    self.panel = Panel::Compose;
                    self.save_status_line(fields);
                }
                super::workflows::StatusLineAction::None => {}
            },
            Panel::Theme(panel) => match panel.key(key) {
                PickerInput::Close => self.panel = Panel::Compose,
                PickerInput::Activate(index) => self.apply_theme(Theme::ALL[index]),
                _ => {}
            },
            Panel::TextCommand(panel) => match panel.input.key(key) {
                super::text_panel::Input::Close => self.panel = Panel::Compose,
                super::text_panel::Input::Submit(draft) => {
                    let command = panel.command;
                    if !self.command_waits(command) {
                        self.panel = Panel::Compose;
                        return self.run_command(command, &draft).await;
                    }
                }
                super::text_panel::Input::None => {}
            },
            Panel::Copy(panel) => match panel.picker.key(key, panel.items.len(), false) {
                PickerInput::Close => self.panel = Panel::Compose,
                PickerInput::Activate(index) => {
                    let text = panel.items[index].1.clone();
                    self.panel = Panel::Compose;
                    self.copy_text(Some(&text));
                }
                _ => {}
            },
            Panel::Queue(panel) => match panel.key(key, self.followups.queued.len()) {
                QueueAction::Close => self.panel = Panel::Compose,
                QueueAction::Edit(index) => self.edit_queued_prompt(index),
                QueueAction::Pause => self.followups.paused = !self.followups.paused,
                QueueAction::Move(from, to) => self.followups.queued.swap(from, to),
                QueueAction::Remove(index) => {
                    self.followups.queued.remove(index);
                }
                QueueAction::None => {}
            },
            Panel::Compose => return self.compose_key(key).await,
            Panel::Pager { .. } | Panel::Help(_) => {}
        }
        Ok(false)
    }
}

impl Panel {
    fn paste(&mut self, text: &str) {
        match self {
            Self::Key(input) => input.insert(text.trim()),
            Self::Commands(panel) => panel.picker.paste(text),
            Self::Catalog(panel) => panel.picker.paste(text),
            Self::Sessions(panel) => panel.paste(text),
            Self::Models(panel) => {
                panel.picker.paste(text);
                panel.pointer.reset();
            }
            Self::Resume(input) => input.paste(text),
            Self::TextCommand(panel) => panel.input.paste(text),
            Self::Attach(panel) => panel.input.paste(text),
            Self::Pager { view, .. } | Self::Help(view) => view.paste(text),
            _ => {}
        }
    }
}
