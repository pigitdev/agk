use std::collections::VecDeque;
use std::future::pending;
use std::path::PathBuf;

use agk_primitives::SecretString;
use anyhow::{Result, ensure};
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent,
};
use futures::StreamExt;
use ratatui::layout::{Position, Rect};
use serde_json::{Value, json};
use tokio::io::DuplexStream;
use zeroize::Zeroizing;

use crate::accounts::{Account, AccountAccess, KeyEntry};
use crate::acp::Client;
use crate::composer::{Composer, paste_burst::PasteBurst};
use crate::terminal::Screen;
use crate::text::safe_text;
use crate::transcript::{Transcript, pager::PagerView, viewport::Viewport};

use self::attachments::Image;
use self::commands::{BuiltIn, edit_line, paste_line, slash_query};
use self::permission::{Decision, Permission};
use self::sessions::Sessions;

pub(crate) mod attachments;
mod commands;
mod footer_hint;
mod layout;
mod permission;
mod pointer;
pub(crate) mod sessions;
mod status;
mod view;

/// ACP workspace and credential metadata for an interactive terminal.
pub struct Options {
    pub workspace: PathBuf,
    pub thread: Option<String>,
    pub accounts: Vec<Account>,
    pub initial_account: usize,
}

type Connector<'a> = dyn Fn(usize, Option<SecretString>) -> Result<DuplexStream> + 'a;

/// Run the terminal using an ACP connection supplied by the host for each account.
/// Keys entered in the terminal are process-local and go only to the connector.
pub async fn run(
    options: Options,
    connect: impl Fn(usize, Option<SecretString>) -> Result<DuplexStream>,
) -> Result<()> {
    run_with_config_observer(options, connect, |_| Ok(())).await
}

/// As in [`run`], with a callback for explicitly selected session settings.
/// The callback receives the active ACP configuration after the host accepts
/// a setting change or the user selects an account.
pub async fn run_with_config_observer(
    options: Options,
    connect: impl Fn(usize, Option<SecretString>) -> Result<DuplexStream>,
    on_config: impl Fn(&[Value]) -> Result<()>,
) -> Result<()> {
    ensure!(
        options.accounts.get(options.initial_account).is_some(),
        "The initial TUI account is unavailable"
    );
    let mut screen = Screen::open(true)?;
    let mut input = EventStream::new();
    let mut app = App::new(options, &connect, &on_config);
    screen.terminal.draw(|frame| view::draw(frame, &mut app))?;

    if app.options.accounts[app.active].access == AccountAccess::MissingKey {
        app.panel = Panel::Accounts(app.account_cursor());
        app.status = "Select a configured account or enter an API key".to_owned();
    } else {
        let thread = app.options.thread.clone();
        app.open(app.active, thread.as_deref(), None).await;
    }

    loop {
        screen.terminal.draw(|frame| view::draw(frame, &mut app))?;
        let timer = if app.composer.active() {
            PasteBurst::recommended_flush_delay()
        } else {
            std::time::Duration::ZERO
        };
        let working =
            app.is_turn() && app.permissions.is_empty() && matches!(app.panel, Panel::Compose);
        tokio::select! {
            event = input.next() => match event.transpose()? {
                Some(event) => {
                    if app.event(event).await? {
                        break;
                    }
                },
                None => break,
            },
            frame = async {
                match app.client.as_mut() {
                    Some(client) => client.receive().await,
                    None => pending().await,
                }
            } => match frame {
                Ok(frame) => app.receive(&frame),
                Err(error) => {
                    app.client = None;
                    app.request = None;
                    app.turn_started_at = None;
                    app.permissions.clear();
                    app.summary.clear();
                    app.transcript.end_turn(false);
                    app.status = error.to_string();
                }
            },
            () = tokio::time::sleep(status::frame_interval()), if working => {},
            () = tokio::time::sleep(timer), if !timer.is_zero() => app.composer.tick(),
        }
    }
    if app.is_turn()
        && let Some(client) = app.client.as_mut()
    {
        let _ = client.cancel().await;
    }
    Ok(())
}

enum Panel {
    Compose,
    Accounts(usize),
    Key(KeyEntry),
    Settings {
        setting: Setting,
        index: usize,
        query: String,
    },
    Usage,
    Commands {
        query: String,
        selected: usize,
    },
    Catalog {
        kind: CatalogKind,
        items: Vec<CatalogItem>,
        selected: usize,
        query: String,
    },
    Resume(String),
    Sessions(Sessions),
    Attach {
        path: String,
        selected: usize,
    },
    Help,
    Pager {
        view: PagerView,
        diffs_only: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogKind {
    Skills,
    Mcp,
}

impl CatalogKind {
    fn key(self) -> &'static str {
        match self {
            Self::Skills => "skills",
            Self::Mcp => "mcp",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Skills => "Skills",
            Self::Mcp => "MCP tools",
        }
    }

    fn instruction(self, id: &str) -> String {
        match self {
            Self::Skills => format!("Use the {id} skill."),
            Self::Mcp => format!("Use the {id} MCP tool."),
        }
    }
}

struct CatalogItem {
    id: String,
    description: String,
    server: Option<String>,
    name: Option<String>,
}

impl CatalogItem {
    fn from_entry(entry: &Value) -> Option<Self> {
        let text = |field: &str| {
            entry[field]
                .as_str()
                .map(|text| safe_text(text).replace(['\n', '\t'], " "))
        };
        Some(Self {
            id: text("id")?,
            description: text("description").unwrap_or_default(),
            server: text("server"),
            name: text("name"),
        })
    }

    fn matches<'a>(items: &'a [Self], query: &str) -> Vec<&'a Self> {
        let query = query.trim().to_ascii_lowercase();
        items
            .iter()
            .filter(|item| {
                query.is_empty()
                    || item.id.to_ascii_lowercase().contains(&query)
                    || item
                        .name
                        .as_ref()
                        .is_some_and(|name| name.to_ascii_lowercase().contains(&query))
                    || item
                        .server
                        .as_ref()
                        .is_some_and(|name| name.to_ascii_lowercase().contains(&query))
                    || item.description.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
enum Setting {
    Permissions,
    Effort,
    Model,
}

impl Setting {
    fn key(self) -> &'static str {
        match self {
            Self::Permissions => "tools",
            Self::Effort => "effort",
            Self::Model => "model",
        }
    }

    fn choices(self, client: &Client, query: &str) -> Vec<(Value, String)> {
        let mut choices = client.choices(self.key());
        if !query.is_empty() {
            let query = query.to_ascii_lowercase();
            choices.retain(|(_, name)| name.to_ascii_lowercase().contains(&query));
        }
        choices
    }

    fn title(self) -> &'static str {
        match self {
            Self::Permissions => "Permission mode",
            Self::Effort => "Reasoning effort",
            Self::Model => "Select model",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Prompt,
    Configuration,
    ModelSelection,
    Catalog(CatalogKind),
    SessionList,
}

#[derive(Clone, PartialEq, Eq)]
enum TranscriptClick {
    Tool(String),
    Latest,
}

struct App<'a> {
    options: Options,
    connect: &'a Connector<'a>,
    on_config: &'a dyn Fn(&[Value]) -> Result<()>,
    active: usize,
    keys: Vec<Option<SecretString>>,
    client: Option<Client>,
    composer: Composer,
    images: Vec<Image>,
    sent_prompt: Option<SentPrompt>,
    retry_prompt: Option<SentPrompt>,
    transcript: Transcript,
    panel: Panel,
    permissions: VecDeque<Permission>,
    request: Option<(u64, RequestKind)>,
    turn_started_at: Option<std::time::Instant>,
    summary: status::LiveSummary,
    status: String,
    scroll: Viewport,
    transcript_area: Rect,
    transcript_hits: Vec<(Rect, TranscriptClick)>,
    transcript_pointer: pointer::Pointer<TranscriptClick>,
    slash_selected: usize,
    slash_hidden: bool,
}

struct SentPrompt {
    text: String,
    images: Vec<Image>,
}

impl<'a> App<'a> {
    fn new(
        options: Options,
        connect: &'a Connector<'a>,
        on_config: &'a dyn Fn(&[Value]) -> Result<()>,
    ) -> Self {
        Self {
            active: options.initial_account,
            keys: vec![None; options.accounts.len()],
            options,
            connect,
            on_config,
            client: None,
            composer: Composer::default(),
            images: Vec::new(),
            sent_prompt: None,
            retry_prompt: None,
            transcript: Transcript::default(),
            panel: Panel::Compose,
            permissions: VecDeque::new(),
            request: None,
            turn_started_at: None,
            summary: status::LiveSummary::default(),
            status: "Opening session…".to_owned(),
            scroll: Viewport::default(),
            transcript_area: Rect::ZERO,
            transcript_hits: Vec::new(),
            transcript_pointer: pointer::Pointer::default(),
            slash_selected: 0,
            slash_hidden: false,
        }
    }

    async fn open(
        &mut self,
        account: usize,
        thread: Option<&str>,
        key: Option<SecretString>,
    ) -> bool {
        let key = key.or_else(|| self.keys[account].clone());
        let mut transcript = Transcript::default();
        let result = match (self.connect)(account, key.clone()) {
            Ok(transport) => {
                Client::open(transport, &self.options.workspace, thread, |update| {
                    transcript.update(update);
                })
                .await
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(client) => {
                transcript.end_turn(false);
                self.transcript = transcript;
                self.client = Some(client);
                self.active = account;
                self.keys[account] = key;
                self.panel = Panel::Compose;
                self.scroll = Viewport::default();
                self.transcript_pointer.reset();
                self.summary.clear();
                self.retry_prompt = None;
                self.status = String::new();
                self.options.thread = None;
                true
            }
            Err(error) => {
                self.status = safe_text(&error.to_string());
                false
            }
        }
    }

    fn is_turn(&self) -> bool {
        self.request
            .is_some_and(|(_, kind)| kind == RequestKind::Prompt)
    }

    fn receive(&mut self, frame: &Value) {
        if let Some(client) = self.client.as_mut() {
            client.update_usage(frame);
        }
        if frame["method"] == "session/request_permission" {
            if let Some(permission) = Permission::from_frame(frame)
                && !self
                    .permissions
                    .iter()
                    .any(|pending| pending.id == permission.id)
            {
                self.transcript
                    .update(&json!({"sessionUpdate":"tool_call_update",
                    "toolCallId":permission.call,"title":permission.tool,"status":"pending"}));
                self.transcript_pointer.reset();
                self.permissions.push_back(permission);
            }
        } else if frame["method"] == "session/update" {
            let update = &frame["params"]["update"];
            if let Some(client) = self.client.as_mut() {
                client.update_config(update);
            }
            match update["sessionUpdate"].as_str() {
                Some("agent_thought_chunk") if self.is_turn() => {
                    if let Some(text) = update["content"]["text"].as_str() {
                        self.summary.append(text);
                    }
                }
                Some("agent_message_chunk" | "tool_call" | "user_message_chunk") => {
                    self.summary.clear();
                }
                _ => {}
            }
            self.transcript.update(update);
            if matches!(
                update["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            ) && let Some(id) = update["toolCallId"].as_str()
            {
                self.permissions.retain(|pending| pending.call != id);
            }
        } else if let Some((id, kind)) = self.request
            && frame["id"].as_u64() == Some(id)
        {
            self.request = None;
            if kind == RequestKind::Prompt {
                self.turn_started_at = None;
                self.summary.clear();
                self.transcript
                    .end_turn(frame["result"]["stopReason"] == "cancelled");
                self.permissions.clear();
                self.finish_prompt(frame);
            }
            if let Some(client) = self.client.as_mut() {
                client.update_config(&frame["result"]);
            }
            self.status = match frame["error"]["message"].as_str() {
                Some(error) => safe_text(error),
                None if frame["result"]["stopReason"] == "cancelled" => "Turn cancelled".to_owned(),
                None => String::new(),
            };
            if kind == RequestKind::SessionList
                && let Panel::Sessions(picker) = &mut self.panel
            {
                picker.update(&frame["result"]);
            }
            if let RequestKind::Catalog(kind) = kind
                && matches!(self.panel, Panel::Compose)
                && let Some(entries) = frame["result"]["entries"].as_array()
            {
                let mut items: Vec<_> =
                    entries.iter().filter_map(CatalogItem::from_entry).collect();
                if kind == CatalogKind::Mcp {
                    items.sort_by(|left, right| {
                        (&left.server, &left.name, &left.id).cmp(&(
                            &right.server,
                            &right.name,
                            &right.id,
                        ))
                    });
                }
                self.panel = Panel::Catalog {
                    kind,
                    items,
                    selected: 0,
                    query: String::new(),
                };
            }
            if kind != RequestKind::Prompt && frame["result"]["configOptions"].is_array() {
                self.remember_config();
                if kind == RequestKind::ModelSelection
                    && matches!(self.panel, Panel::Compose)
                    && self
                        .client
                        .as_ref()
                        .is_some_and(|client| client.choices(Setting::Effort.key()).len() > 1)
                {
                    self.open_setting(Setting::Effort);
                }
            }
        }
    }

    fn remember_config(&mut self) {
        if let Some(client) = &self.client
            && let Err(error) = (self.on_config)(client.config_options())
        {
            self.status = safe_text(&error.to_string());
        }
    }

    async fn event(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => return self.key(key).await,
            Event::Mouse(event) => self.mouse(event).await?,
            Event::Resize(..) | Event::FocusLost => {
                self.transcript_pointer.reset();
                if let Some(permission) = self.permissions.front_mut() {
                    permission.reset_pointer();
                }
            }
            Event::Paste(mut text) => {
                if self.permissions.is_empty() {
                    match &mut self.panel {
                        Panel::Key(input) => input.insert(text.trim()),
                        Panel::Compose => {
                            self.composer.explicit_paste(&text);
                            self.slash_hidden = false;
                            self.slash_selected = 0;
                        }
                        Panel::Commands { query, selected } => {
                            paste_line(query, &text);
                            *selected = 0;
                        }
                        Panel::Catalog {
                            kind: CatalogKind::Mcp,
                            query,
                            selected,
                            ..
                        } => {
                            paste_line(query, &text);
                            *selected = 0;
                        }
                        Panel::Settings {
                            setting: Setting::Model,
                            index,
                            query,
                        } => {
                            paste_line(query, &text);
                            *index = 0;
                        }
                        Panel::Resume(thread) => paste_line(thread, &text),
                        Panel::Sessions(picker) => {
                            paste_line(&mut picker.query, &text);
                            picker.selected = 0;
                        }
                        Panel::Attach { path, .. } => paste_line(path, &text),
                        Panel::Pager { view, .. } => view.paste(&text),
                        _ => {}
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

    async fn mouse(&mut self, event: MouseEvent) -> Result<()> {
        if let Some(permission) = self.permissions.front_mut()
            && let Some(decision) = permission.mouse(event)
        {
            self.respond_to_permission(decision).await?;
            return Ok(());
        }
        if self.permissions.is_empty()
            && let Panel::Pager { view, .. } = &mut self.panel
        {
            view.mouse(event);
            return Ok(());
        }
        if self.permissions.is_empty()
            && (!matches!(self.panel, Panel::Compose) || self.slash_open())
        {
            self.transcript_pointer.reset();
            return Ok(());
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
        Ok(())
    }

    async fn respond_to_permission(&mut self, decision: Decision) -> Result<()> {
        if let Some(permission) = self.permissions.pop_front()
            && let Some(client) = self.client.as_mut()
        {
            let option = permission.option(decision);
            client.respond(permission.id, option).await?;
            let status = match decision {
                Decision::Allow => "in_progress",
                Decision::Deny => "denied",
                Decision::Cancel => "cancelled",
            };
            self.transcript
                .update(&json!({"sessionUpdate":"tool_call_update",
                "toolCallId":permission.call,"status":status}));
        }
        Ok(())
    }

    async fn key(&mut self, key: KeyEvent) -> Result<bool> {
        let control_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(permission) = self.permissions.front_mut() {
            if let Some(decision) = permission.key(key) {
                self.respond_to_permission(decision).await?;
            } else if control_c && let Some(client) = self.client.as_mut() {
                client.cancel().await?;
                self.status = "Cancelling…".to_owned();
            }
            return Ok(false);
        }

        if let Panel::Pager { view, .. } = &mut self.panel {
            if let Some(text) = view.copy(key) {
                crate::terminal::copy_transcript_selection(&text)?;
            } else if view.handle_key_event(key) {
                self.panel = Panel::Compose;
            }
            return Ok(false);
        }

        if matches!(self.panel, Panel::Compose) {
            if key.code == KeyCode::Char('r')
                && key.modifiers == KeyModifiers::CONTROL
                && self.request.is_none()
                && self.composer.text().is_empty()
                && self.images.is_empty()
                && let Some(retry) = self.retry_prompt.take()
            {
                self.images = retry.images;
                return self.submit(retry.text).await;
            }
            if self.scroll.key(key) {
                self.transcript.clear_activity_focus();
                self.transcript_pointer.reset();
                return Ok(false);
            }
            if key.code == KeyCode::Char('t')
                && key.modifiers == KeyModifiers::CONTROL
                && key.kind == KeyEventKind::Press
            {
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

        if control_c
            || (key.code == KeyCode::Esc && self.is_turn() && matches!(self.panel, Panel::Compose))
        {
            if self.is_turn()
                && let Some(client) = self.client.as_mut()
            {
                client.cancel().await?;
                self.status = "Cancelling…".to_owned();
                return Ok(false);
            }
            return Ok(true);
        }

        if key.code == KeyCode::Char('p')
            && key.modifiers == KeyModifiers::CONTROL
            && key.kind == KeyEventKind::Press
            && matches!(self.panel, Panel::Compose)
            && self.request.is_none()
        {
            self.panel = Panel::Commands {
                query: String::new(),
                selected: 0,
            };
            return Ok(false);
        }
        if (key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers == KeyModifiers::SHIFT))
            && matches!(self.panel, Panel::Compose)
            && self.request.is_none()
            && key.kind == KeyEventKind::Press
        {
            self.cycle_permissions().await?;
            return Ok(false);
        }

        match &mut self.panel {
            Panel::Catalog {
                kind,
                items,
                selected,
                query,
            } => {
                let matches = CatalogItem::matches(items, query);
                match key.code {
                    KeyCode::Esc => self.panel = Panel::Compose,
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => {
                        *selected = (*selected + 1).min(matches.len().saturating_sub(1))
                    }
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        if let Some(item) = matches.get(*selected) {
                            let mut draft = self.composer.text().to_owned();
                            if !draft.is_empty() {
                                draft.push('\n');
                            }
                            draft.push_str(&kind.instruction(&item.id));
                            self.composer.replace(&draft);
                            self.panel = Panel::Compose;
                        }
                    }
                    _ => {
                        if *kind == CatalogKind::Mcp && edit_line(query, key) {
                            *selected = 0;
                        }
                    }
                }
            }
            Panel::Commands { query, selected } => {
                let commands = BuiltIn::matching(query, true);
                match key.code {
                    KeyCode::Esc => self.panel = Panel::Compose,
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => {
                        *selected = (*selected + 1).min(commands.len().saturating_sub(1))
                    }
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        if let Some(command) = commands.get(*selected).copied() {
                            self.panel = Panel::Compose;
                            return self.run_command(command, "").await;
                        }
                    }
                    _ => {
                        if edit_line(query, key) {
                            *selected = 0;
                        }
                    }
                }
            }
            Panel::Resume(thread) => match key.code {
                KeyCode::Esc => self.panel = Panel::Compose,
                KeyCode::Enter if key.kind == KeyEventKind::Press && !thread.trim().is_empty() => {
                    let thread = thread.trim().to_owned();
                    self.panel = Panel::Compose;
                    self.open(self.active, Some(&thread), None).await;
                }
                _ => {
                    edit_line(thread, key);
                }
            },
            Panel::Sessions(picker) => {
                let items = picker.matching();
                match key.code {
                    KeyCode::Esc => self.panel = Panel::Compose,
                    KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
                    KeyCode::Down => picker.selected = (picker.selected + 1).min(items.len()),
                    KeyCode::PageDown if self.request.is_none() && picker.next.is_some() => {
                        if let Some(client) = self.client.as_mut() {
                            let id = client
                                .list_sessions(&self.options.workspace, picker.next.as_deref())
                                .await?;
                            self.request = Some((id, RequestKind::SessionList));
                        }
                    }
                    KeyCode::Enter if key.kind == KeyEventKind::Press && self.request.is_none() => {
                        if let Some(thread) = items.get(picker.selected) {
                            let id = thread.id.clone();
                            let model = thread.model.clone();
                            let account = self.account_for_model(&model).unwrap_or(self.active);
                            if self.options.accounts[account].access == AccountAccess::MissingKey
                                && self.keys[account].is_none()
                            {
                                self.status = format!(
                                    "Configure {} in /accounts to open this session",
                                    self.options.accounts[account].name
                                );
                            } else {
                                self.open(account, Some(&id), None).await;
                            }
                        } else {
                            self.panel = Panel::Resume(String::new());
                        }
                    }
                    _ => {
                        if edit_line(&mut picker.query, key) {
                            picker.selected = 0;
                        }
                    }
                }
            }
            Panel::Attach { path, selected } => match key.code {
                KeyCode::Esc => self.panel = Panel::Compose,
                KeyCode::Up => *selected = selected.saturating_sub(1),
                KeyCode::Down => {
                    *selected = (*selected + 1).min(self.images.len().saturating_sub(1))
                }
                KeyCode::Delete if !self.images.is_empty() => {
                    self.images.remove((*selected).min(self.images.len() - 1));
                    *selected = (*selected).min(self.images.len().saturating_sub(1));
                }
                KeyCode::Enter if key.kind == KeyEventKind::Press && !path.trim().is_empty() => {
                    let path = path.clone();
                    if self.add_image(&path) {
                        self.panel = Panel::Compose;
                    }
                }
                _ => {
                    edit_line(path, key);
                }
            },
            Panel::Accounts(index) => {
                let rows = account_rows(&self.options);
                match key.code {
                    KeyCode::Up => *index = index.saturating_sub(1),
                    KeyCode::Down => *index = (*index + 1).min(rows.len().saturating_sub(1)),
                    KeyCode::Esc => self.panel = Panel::Compose,
                    KeyCode::Char('k') | KeyCode::Enter => {
                        if let Some(&(account, model)) = rows.get(*index) {
                            if self.options.accounts[account].key_variable.is_some()
                                && (key.code == KeyCode::Char('k')
                                    || (self.keys[account].is_none()
                                        && self.options.accounts[account].access
                                            == AccountAccess::MissingKey))
                            {
                                self.panel = Panel::Key(KeyEntry::new(account, model));
                            } else if key.code == KeyCode::Enter {
                                self.select_account(account, model, None).await?;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Panel::Key(input) => match key.code {
                KeyCode::Esc => self.panel = Panel::Accounts(self.account_cursor()),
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
                        std::mem::replace(&mut self.panel, Panel::Accounts(cursor))
                    {
                        let (account, model) = (input.account, input.model);
                        if let Some(key) = input.finish() {
                            self.select_account(account, model, Some(key)).await?;
                        }
                    }
                }
                _ => {}
            },
            Panel::Settings {
                setting,
                index,
                query,
            } => {
                let Some(client) = self.client.as_mut() else {
                    self.panel = Panel::Compose;
                    return Ok(false);
                };
                let config = setting.key();
                let rows = setting.choices(client, query);
                match key.code {
                    KeyCode::Up => *index = index.saturating_sub(1),
                    KeyCode::Down => *index = (*index + 1).min(rows.len().saturating_sub(1)),
                    KeyCode::Esc => self.panel = Panel::Compose,
                    KeyCode::Enter if key.kind == KeyEventKind::Press => {
                        if let Some((value, _)) = rows.get(*index) {
                            let id = client.configure(config, value.clone()).await?;
                            let kind = match setting {
                                Setting::Model => RequestKind::ModelSelection,
                                _ => RequestKind::Configuration,
                            };
                            self.request = Some((id, kind));
                            self.panel = Panel::Compose;
                        }
                    }
                    _ => {
                        if matches!(setting, Setting::Model) && edit_line(query, key) {
                            *index = 0;
                        }
                    }
                }
            }
            Panel::Help | Panel::Usage => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.panel = Panel::Compose;
                }
            }
            Panel::Compose => return self.compose_key(key).await,
            Panel::Pager { .. } => {}
        }
        Ok(false)
    }

    async fn cycle_permissions(&mut self) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.status = "Open a session to select a permission mode".to_owned();
            return Ok(());
        };
        let mut values = client.choices("tools");
        values.retain(|(value, _)| value != "none");
        if !values.is_empty() {
            let next = values
                .iter()
                .position(|(value, _)| Some(value) == client.selected("tools"))
                .map_or(0, |index| (index + 1) % values.len());
            let id = client.configure("tools", values[next].0.clone()).await?;
            self.request = Some((id, RequestKind::Configuration));
        }
        Ok(())
    }

    fn slash_open(&self) -> bool {
        self.request.is_none() && !self.slash_hidden && slash_query(self.composer.text())
    }

    async fn compose_key(&mut self, key: KeyEvent) -> Result<bool> {
        self.composer.tick();
        if self.slash_open() && key.modifiers.is_empty() {
            let commands = BuiltIn::matching(self.composer.text(), false);
            match key.code {
                KeyCode::Up => {
                    self.slash_selected = self.slash_selected.saturating_sub(1);
                    return Ok(false);
                }
                KeyCode::Down => {
                    self.slash_selected =
                        (self.slash_selected + 1).min(commands.len().saturating_sub(1));
                    return Ok(false);
                }
                KeyCode::Tab | KeyCode::Enter
                    if key.kind == KeyEventKind::Press && !self.composer.active() =>
                {
                    if let Some(command) = commands.get(self.slash_selected).copied() {
                        if key.code == KeyCode::Tab {
                            let text = if command == BuiltIn::Resume {
                                "/resume "
                            } else {
                                command.name()
                            };
                            self.composer.replace(text);
                            self.slash_hidden = true;
                            return Ok(false);
                        }
                        self.composer.replace("");
                        return self.run_command(command, "").await;
                    }
                    self.status = "No matching command".to_owned();
                    return Ok(false);
                }
                KeyCode::Esc => {
                    self.slash_hidden = true;
                    return Ok(false);
                }
                _ => {}
            }
        }
        if key.code == KeyCode::Tab
            && key.modifiers.is_empty()
            && key.kind == KeyEventKind::Press
            && !self.images.is_empty()
            && self.request.is_none()
        {
            self.panel = Panel::Attach {
                path: String::new(),
                selected: 0,
            };
            return Ok(false);
        }
        self.slash_selected = 0;
        // Leaving the menu with Esc keeps the typed draft. Editing it reopens the matches.
        if matches!(
            key.code,
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
        ) {
            self.slash_hidden = false;
        }
        if let Some(prompt) = self.composer.key(key, self.request.is_none()) {
            return self.submit(prompt).await;
        }
        if key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && key.kind == KeyEventKind::Press
            && self.request.is_none()
            && self.composer.text().is_empty()
            && !self.images.is_empty()
        {
            return self.submit(String::new()).await;
        }
        Ok(false)
    }

    async fn select_account(
        &mut self,
        account: usize,
        model: usize,
        key: Option<SecretString>,
    ) -> Result<()> {
        if key.is_some() || self.client.is_none() || account != self.active {
            let thread = self
                .options
                .thread
                .clone()
                .filter(|_| self.active == account);
            if !self.open(account, thread.as_deref(), key).await {
                return Ok(());
            }
        } else {
            self.panel = Panel::Compose;
        }
        if let Some(client) = self.client.as_mut()
            && self.active == account
            && let Some(selected) = self.options.accounts[account].models.get(model)
            && client.model != *selected
        {
            let id = client.configure("model", json!(selected)).await?;
            self.request = Some((id, RequestKind::Configuration));
        } else {
            self.remember_config();
        }
        Ok(())
    }

    async fn submit(&mut self, prompt: String) -> Result<bool> {
        if let Some((command, args)) = BuiltIn::parse(&prompt) {
            return self.run_command(command, args).await;
        }
        if let Some(client) = self.client.as_mut() {
            if !self.images.is_empty() && !client.accepts_images() {
                self.composer.replace(&prompt);
                self.status =
                    "This model cannot receive images · /model Choose or /attach Remove".to_owned();
                return Ok(false);
            }
            let id = client.prompt(&prompt, &self.images).await?;
            self.request = Some((id, RequestKind::Prompt));
            self.turn_started_at = Some(std::time::Instant::now());
            self.status = String::new();
            self.composer.remember(&prompt);
            let mut label = prompt.clone();
            for image in &self.images {
                if !label.is_empty() {
                    label.push('\n');
                }
                label.push_str(&format!("[Image: {}]", safe_text(&image.name)));
            }
            self.transcript.submit(&label);
            self.sent_prompt = Some(SentPrompt {
                text: prompt,
                images: std::mem::take(&mut self.images),
            });
            self.retry_prompt = None;
            self.scroll.latest();
            self.summary.clear();
        } else {
            self.composer.replace(&prompt);
            self.status = "Select an account to start a session".to_owned();
            self.panel = Panel::Accounts(self.account_cursor());
        }
        Ok(false)
    }

    fn finish_prompt(&mut self, frame: &Value) {
        let Some(prompt) = self.sent_prompt.take() else {
            return;
        };
        if frame["error"]["data"]["retryable"] == true {
            self.retry_prompt = Some(prompt);
        } else if !prompt.images.is_empty() && frame["error"]["code"] == -32602 {
            self.transcript.remove_unsent();
            if self.composer.text().is_empty() {
                self.composer.replace(&prompt.text);
            }
            self.images = prompt.images;
        }
    }

    fn add_image(&mut self, path: &str) -> bool {
        let pending = (|| -> Result<()> {
            ensure!(
                self.client.as_ref().is_some_and(Client::accepts_images),
                "Choose a model that accepts images with /model"
            );
            ensure!(
                self.images.len() < attachments::MAX_IMAGES,
                "A draft can contain up to four images"
            );
            let image = Image::new(&self.options.workspace, path)?;
            if !self.images.iter().any(|existing| existing.matches(&image)) {
                self.images.push(image);
            }
            Ok(())
        })();
        self.status = pending
            .as_ref()
            .err()
            .map_or_else(String::new, |error| safe_text(&error.to_string()));
        pending.is_ok()
    }

    async fn run_command(&mut self, command: BuiltIn, args: &str) -> Result<bool> {
        if !args.is_empty() && !matches!(command, BuiltIn::Resume | BuiltIn::Attach) {
            self.status = format!("{} takes no arguments", command.name());
            return Ok(false);
        }
        match command {
            BuiltIn::Quit => return Ok(true),
            BuiltIn::Accounts => self.panel = Panel::Accounts(self.account_cursor()),
            BuiltIn::Model => self.open_setting(Setting::Model),
            BuiltIn::Permissions => self.open_setting(Setting::Permissions),
            BuiltIn::Effort => self.open_setting(Setting::Effort),
            BuiltIn::Usage => self.panel = Panel::Usage,
            BuiltIn::Skills => self.open_catalog(CatalogKind::Skills).await?,
            BuiltIn::Mcp => self.open_catalog(CatalogKind::Mcp).await?,
            BuiltIn::Attach if args.is_empty() => {
                self.panel = Panel::Attach {
                    path: String::new(),
                    selected: 0,
                }
            }
            BuiltIn::Attach => {
                self.add_image(args);
            }
            BuiltIn::Help => self.panel = Panel::Help,
            BuiltIn::Diff => {
                self.panel = Panel::Pager {
                    view: PagerView::new(false),
                    diffs_only: true,
                }
            }
            BuiltIn::New => {
                self.open(self.active, None, None).await;
            }
            BuiltIn::Resume if args.is_empty() => {
                if let Some(client) = self.client.as_mut() {
                    let id = client.list_sessions(&self.options.workspace, None).await?;
                    self.request = Some((id, RequestKind::SessionList));
                    self.status.clear();
                    self.panel = Panel::Sessions(Sessions::default());
                } else {
                    self.panel = Panel::Resume(String::new());
                }
            }
            BuiltIn::Resume => {
                self.open(self.active, Some(args), None).await;
            }
        }
        Ok(false)
    }

    async fn open_catalog(&mut self, kind: CatalogKind) -> Result<()> {
        if let Some(client) = self.client.as_mut() {
            let id = client.catalog(kind.key()).await?;
            self.request = Some((id, RequestKind::Catalog(kind)));
        } else {
            self.status = "Open a session from /accounts to browse its catalog".to_owned();
        }
        Ok(())
    }

    fn open_setting(&mut self, setting: Setting) {
        let selected = self.client.as_ref().and_then(|client| {
            client
                .choices(setting.key())
                .iter()
                .position(|(value, _)| Some(value) == client.selected(setting.key()))
        });
        self.panel = Panel::Settings {
            setting,
            index: selected.unwrap_or(0),
            query: String::new(),
        };
    }

    fn account_cursor(&self) -> usize {
        account_rows(&self.options)
            .iter()
            .position(|&(account, model)| {
                self.active == account
                    && self.client.as_ref().is_none_or(|client| {
                        self.options.accounts[account].models.get(model) == Some(&client.model)
                    })
            })
            .unwrap_or(0)
    }

    fn account_for_model(&self, model: &str) -> Option<usize> {
        let (provider, _) = model.split_once('/')?;
        self.options.accounts.iter().position(|account| {
            account.models.iter().any(|model| {
                model
                    .split_once('/')
                    .is_some_and(|(prefix, _)| prefix == provider)
            })
        })
    }
}

fn account_rows(options: &Options) -> Vec<(usize, usize)> {
    options
        .accounts
        .iter()
        .enumerate()
        .flat_map(|(account, details)| {
            (0..details.models.len().max(1)).map(move |model| (account, model))
        })
        .collect()
}
