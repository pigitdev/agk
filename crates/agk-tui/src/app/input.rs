use std::time::Instant;

use anyhow::Result;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use serde_json::json;

use crate::{bindings::Action, theme::Theme, transcript::pager::PagerView};

use super::attachments::AttachmentAction;
use super::choice_panels::QueueAction;
use super::notice::Notice;
use super::permission::Decision;
use super::picker::{Input as PickerInput, Picker};
use super::plans::{DividerEvent, PlanKeyAction};
use super::sessions::SessionEdit;
use super::tray::complete_path;
use super::{App, MenuClick, Panel, PickerPanel, RequestKind, TranscriptClick, confirm_quit};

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
                    if let DividerEvent::Released(share) = self.plans.finish_drag() {
                        self.save_side_pane_share(share);
                    }
                }
                self.plans.cancel_drag();
                if matches!(event, Event::Resize(..)) {
                    // Rows wrap again at the new width.
                    self.clear_selections();
                }
                self.quit_deadline = None;
                self.transcript_pointer.reset();
                self.menu_pointer.reset();
                self.pane_pointer.reset();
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
                    if matches!(self.panel, Panel::Compose) && self.plans.paste(&text) {
                        // The pane's own line took it.
                    } else if matches!(self.panel, Panel::Compose) {
                        if !self.paste_attachment(&text) {
                            self.composer.explicit_paste(&text);
                        }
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
        let position = Position::new(event.column, event.row);
        // A selection being dragged follows the pointer anywhere.
        if self.drag_selection(event) {
            return Ok(false);
        }
        if self.permissions.is_empty() && matches!(self.panel, Panel::Compose) {
            // A drag of the divider holds every event until it ends.
            match self
                .plans
                .divider_mouse(event, self.divider_area, self.side_pane_area)
            {
                DividerEvent::Ignored => {}
                DividerEvent::Dragging => {
                    self.pane_pointer.reset();
                    self.transcript_pointer.reset();
                    return Ok(false);
                }
                DividerEvent::Released(share) => {
                    self.save_side_pane_share(share);
                    return Ok(false);
                }
            }
        }
        if self.permissions.is_empty()
            && matches!(self.panel, Panel::Compose)
            && self.side_pane_area.contains(position)
        {
            self.aside_selection(event);
            let click = self.pane_pointer.click(event, &self.plans.hits);
            let over_tabs = self.plans.tab_strip.contains(position);
            let workspace = self.options.workspace.clone();
            match event.kind {
                // The wheel over the tab strip steps through the tabs.
                MouseEventKind::ScrollUp if over_tabs => {
                    self.plans.key(plain_key(KeyCode::Char('[')), &workspace);
                }
                MouseEventKind::ScrollDown if over_tabs => {
                    self.plans.key(plain_key(KeyCode::Char(']')), &workspace);
                }
                MouseEventKind::ScrollUp => self.plans.scroll_active(-3),
                MouseEventKind::ScrollDown => self.plans.scroll_active(3),
                MouseEventKind::Down(MouseButton::Left) if event.modifiers.is_empty() => {
                    self.plans.focused = true;
                }
                _ => {}
            }
            if let Some(click) = click {
                let action = self.plans.click(click, &workspace);
                self.plan_action(action).await?;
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
            self.plans.focused = false;
            self.plans.zoomed = false;
            self.transcript_pointer.reset();
            self.menu_pointer.reset();
            self.clear_selections();
            self.transcript.clear_activity_focus();
            self.tray_focus = None;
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
        // A click in the conversation moves focus back to it.
        if self.plans.focused
            && event.kind == MouseEventKind::Down(MouseButton::Left)
            && event.modifiers.is_empty()
            && self.transcript_area.contains(position)
        {
            self.plans.focused = false;
            self.plans.zoomed = false;
        }
        if self.transcript_area.contains(position) {
            self.conversation_selection(event);
        }
        let click = self.transcript_pointer.click(event, &self.transcript_hits);
        if self.transcript_area.contains(position) && self.scroll.wheel(event.kind) {
            self.transcript.clear_activity_focus();
            // Letting go of a selection leaves the view where the wheel put it.
            self.selection_followed = false;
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
            Some(TranscriptClick::Plan(crate::transcript::PlanButton::Start)) => {
                self.start_planned().await?;
            }
            Some(TranscriptClick::Plan(crate::transcript::PlanButton::Open(slug))) => {
                let workspace = self.options.workspace.clone();
                self.plans.open_plan(&workspace, &slug);
            }
            None => {}
        }
        Ok(false)
    }

    async fn plan_action(&mut self, action: PlanKeyAction) -> Result<()> {
        match action {
            PlanKeyAction::None | PlanKeyAction::FocusMain => {}
            PlanKeyAction::NewPlan => self.start_new_plan(),
            PlanKeyAction::EditPlan(path) => self.pending_edit_file = Some(path),
            PlanKeyAction::EditRecipes(path) => self.pending_edit_file = Some(path),
            PlanKeyAction::WriteRecipes => self.write_recipes().await,
            PlanKeyAction::Flash(message) => self.flash(message),
            PlanKeyAction::RetryDraft(draft) => self.plan_draft_action(&draft, true).await?,
            PlanKeyAction::DismissDraft(draft) => self.plan_draft_action(&draft, false).await?,
            PlanKeyAction::Revise(slug) => self.revise_draft(&slug).await?,
            PlanKeyAction::StartRun(slug) => self.start_plan_run(&slug).await?,
            PlanKeyAction::StartTrusted(slug) => self.start_trusted_plan_run(&slug).await?,
            PlanKeyAction::PauseRun(slug) => self.pause_plan_run(&slug).await?,
            PlanKeyAction::WaitForMachine { slug, task } => {
                self.plan_task_waits(&slug, task).await?;
            }
            PlanKeyAction::AddTask(line) => self.add_plan_task(*line).await?,
            PlanKeyAction::StopRun(slug) => self.stop_plan_run(&slug).await?,
            PlanKeyAction::DeletePlan(slug) => self.delete_plan(&slug).await?,
            PlanKeyAction::AnswerCard { slug, card, choice } => {
                self.plans.change_task(&slug, card, choice);
                self.answer_plan_card(&slug, card, choice).await?;
            }
            PlanKeyAction::LoadTranscript { slug, thread } => {
                self.load_agent_transcript(&slug, &thread).await?;
            }
            PlanKeyAction::Ship(id, act) => self.ship_act(id, act).await?,
            PlanKeyAction::Copy(text) => {
                self.clipboard.copy(text);
                self.flash("Copied the note".to_owned());
            }
        }
        Ok(())
    }

    fn save_side_pane_share(&mut self, share: f64) {
        if let Some(save) = self.save_side_pane_share
            && let Err(error) = save(share)
        {
            self.show_notice(Notice::error(&format!(
                "Could not save the side pane width: {error}"
            )));
        }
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
        if decision == Decision::Cancel {
            // Esc stops the turn: every waiting request is answered as
            // cancelled before the turn itself is cancelled.
            while !self.permissions.is_empty() {
                self.answer_permission(Decision::Cancel).await?;
            }
            return self.interrupt_turn().await;
        }
        self.answer_permission(decision).await
    }

    async fn answer_permission(&mut self, decision: Decision) -> Result<()> {
        let Some(permission) = self.permissions.pop_front() else {
            return Ok(());
        };
        if let Some(client) = self.client.as_mut() {
            let option = permission.option(decision);
            client.respond(permission.id, option).await?;
            let status = match decision {
                Decision::Allow | Decision::AllowAlways => "in_progress",
                Decision::Deny => "denied",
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
        if !matches!(self.panel, Panel::Pager { .. } | Panel::Help(_)) && self.selection_key(key) {
            self.quit_deadline = None;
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
                self.copy_out(text);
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
            // Ctrl+7 is both keys on older terminals; with no pane open it undoes.
            if Action::TogglePane.matches(key)
                && key.kind == KeyEventKind::Press
                && (self.plans.open || !Action::Undo.matches(key))
            {
                self.composer.finish_paste();
                self.plans.toggle_focus(&self.options.workspace);
                return Ok(false);
            }
            if self.plans.open && self.plans.focused {
                let action = self.plans.key(key, &self.options.workspace);
                self.plan_action(action).await?;
                return Ok(false);
            }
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
                self.tray = retry.tray;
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
        if key.code == KeyCode::Esc && matches!(self.panel, Panel::Compose) && !self.slash_open() {
            if self.tray_focus.take().is_some() {
                return Ok(false);
            }
            if self.notice.take().is_some() {
                return Ok(false);
            }
        }

        if Action::Palette.matches(key)
            && key.kind == KeyEventKind::Press
            && matches!(self.panel, Panel::Compose)
        {
            self.open_command_list();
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
            Panel::Resume(input) => match input.key(key) {
                super::text_panel::Input::Close => self.panel = Panel::Compose,
                super::text_panel::Input::Submit(thread) => {
                    self.panel = Panel::Compose;
                    self.open(self.active, Some(&thread), None).await;
                }
                super::text_panel::Input::None => {}
            },
            Panel::Sessions(panel) => {
                // Letters go to the filter, so rename and delete use Ctrl
                // keys; F2 and Del work too.
                let control = key.modifiers == KeyModifiers::CONTROL;
                let plain = key.modifiers.is_empty();
                let delete_key = (control && key.code == KeyCode::Char('d'))
                    || (plain && key.code == KeyCode::Delete);
                let rename_key = (control && key.code == KeyCode::Char('r'))
                    || (plain && key.code == KeyCode::F(2));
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
                        // A second ^D deletes; any other key keeps the session.
                        SessionEdit::Delete { id } => {
                            if key.kind != KeyEventKind::Press {
                                return Ok(false);
                            }
                            if !delete_key {
                                panel.edit = None;
                                return Ok(false);
                            }
                            Some((id.clone(), None))
                        }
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
                if key.kind == KeyEventKind::Press && Action::KillStart.matches(key) {
                    panel.picker = Picker::default();
                    return Ok(false);
                }
                let current = self
                    .client
                    .as_ref()
                    .map(|client| client.session.clone())
                    .unwrap_or_default();
                let rows = panel.matching(&current);
                if key.kind == KeyEventKind::Press
                    && self.request.is_none()
                    && (rename_key || delete_key)
                    && let Some(target) = rows.get(panel.picker.selected)
                {
                    panel.edit = Some(if rename_key {
                        SessionEdit::Rename {
                            id: target.id.clone(),
                            input: super::text_panel::TextPanel::with_text(
                                target.title.clone().unwrap_or_default(),
                            ),
                        }
                    } else {
                        SessionEdit::Delete {
                            id: target.id.clone(),
                        }
                    });
                    return Ok(false);
                }
                let selection = rows
                    .get(panel.picker.selected)
                    .map(|thread| (thread.id.clone(), thread.model.clone()));
                // A typed or pasted ID with no row of its own opens directly.
                let typed = rows
                    .is_empty()
                    .then(|| panel.typed_id().map(str::to_owned))
                    .flatten();
                let count = rows.len().max(usize::from(typed.is_some()));
                match panel.picker.key(key, count, true) {
                    PickerInput::Close => self.panel = Panel::Compose,
                    PickerInput::Activate(_) if self.request.is_none() => {
                        if let Some((id, model)) = selection {
                            self.open_saved_session(&id, &model).await;
                        } else if let Some(id) = typed {
                            self.panel = Panel::Compose;
                            self.open(self.active, Some(&id), None).await;
                        }
                    }
                    _ => {}
                }
            }
            Panel::Attach(panel) => {
                let action = panel.key(key, self.tray.items.len());
                // ⇥ completes the typed path from the workspace, and the rest
                // of the matching path is offered as a ghost while typing.
                let typed = panel.input.draft().trim().to_owned();
                panel.completion = complete_path(&self.options.workspace, &typed);
                if matches!(action, AttachmentAction::Complete)
                    && let Some(completion) = panel.completion.take()
                {
                    panel.input.paste(&completion[typed.len()..]);
                }
                match action {
                    AttachmentAction::Close => self.panel = Panel::Compose,
                    AttachmentAction::Remove(index) => self.remove_attachment(index),
                    AttachmentAction::Add(path) if self.add_attachment(&path) => {
                        self.panel = Panel::Compose;
                        self.tray_focus = None;
                    }
                    _ => {}
                }
            }
            Panel::Accounts(_) => self.accounts_key(key).await?,
            Panel::Region(_) => self.regions_key(key),
            Panel::Key(_) => self.key_entry_key(key).await?,
            Panel::AddAccount(_) => self.add_provider_key(key),
            Panel::AccountForm(_) => self.account_form_key(key).await?,
            Panel::Machines(_) => self.machines_key(key)?,
            Panel::MachineForm(_) => self.machine_form_key(key)?,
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
            Panel::Usage(_) => self.usage_key(key.code).await?,
            Panel::Status => match key.code {
                KeyCode::Esc | KeyCode::Enter => self.panel = Panel::Compose,
                KeyCode::Char('y') => {
                    let id = self.client.as_ref().map(|client| client.session.clone());
                    self.copy_text(id.as_deref());
                }
                _ => {}
            },
            Panel::Statusline(panel) => match panel.key(key) {
                super::workflows::StatusLineAction::Close => self.panel = Panel::Compose,
                super::workflows::StatusLineAction::Save(fields) => {
                    self.panel = Panel::Compose;
                    self.save_status_line(fields);
                }
                super::workflows::StatusLineAction::None => {}
            },
            Panel::Test(_) => self.test_key(key).await,
            Panel::Theme(panel) => match panel.key(key) {
                PickerInput::Close => self.panel = Panel::Compose,
                PickerInput::Activate(index) => self.apply_theme(Theme::ALL[index]),
                _ => {}
            },
            Panel::TextCommand(panel) => match panel.input.key(key) {
                super::text_panel::Input::Close => self.panel = Panel::Compose,
                super::text_panel::Input::Submit(draft) => {
                    let command = panel.command;
                    if !self.command_waits(command, &draft) {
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
            Panel::Preview { .. } => {
                if key.kind == KeyEventKind::Press
                    && matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q'))
                {
                    self.panel = Panel::Compose;
                }
            }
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
            Self::AccountForm(form) => form.paste(text),
            Self::MachineForm(form) => form.paste(text),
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

fn plain_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
