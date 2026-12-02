use std::collections::VecDeque;
use std::future::pending;
use std::path::PathBuf;

use agk_primitives::SecretString;
use anyhow::{Result, ensure};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::io::DuplexStream;
use zeroize::Zeroizing;

use crate::accounts::{Account, AccountAccess, KeyEntry};
use crate::acp::Client;
use crate::composer::{Composer, paste_burst::PasteBurst};
use crate::terminal::Screen;
use crate::text::safe_text;
use crate::transcript::{Transcript, pager::PagerView};

use self::commands::{BuiltIn, edit_line, paste_line, slash_query};

mod commands;
mod footer_hint;
mod layout;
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
    let mut screen = Screen::open()?;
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
                    app.transcript.finish();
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
}

struct Permission {
    id: Value,
    title: String,
    detail: String,
    allow: Option<String>,
    deny: Option<String>,
}

impl Permission {
    fn from_frame(frame: &Value) -> Self {
        let params = &frame["params"];
        let tool = &params["toolCall"];
        let option_id = |kind| {
            params["options"]
                .as_array()?
                .iter()
                .find(|option| option["kind"] == kind)?["optionId"]
                .as_str()
                .map(str::to_owned)
        };
        let detail = &tool["rawInput"];
        Self {
            id: frame["id"].clone(),
            title: safe_text(tool["title"].as_str().unwrap_or("Allow this tool call?")),
            detail: if detail.is_null() {
                String::new()
            } else {
                safe_text(&detail.to_string())
            },
            allow: option_id("allow_once"),
            deny: option_id("reject_once"),
        }
    }
}

struct App<'a> {
    options: Options,
    connect: &'a Connector<'a>,
    on_config: &'a dyn Fn(&[Value]) -> Result<()>,
    active: usize,
    keys: Vec<Option<SecretString>>,
    client: Option<Client>,
    composer: Composer,
    transcript: Transcript,
    panel: Panel,
    permissions: VecDeque<Permission>,
    request: Option<(u64, RequestKind)>,
    turn_started_at: Option<std::time::Instant>,
    status: String,
    scroll: usize,
    slash_selected: usize,
    slash_hidden: bool,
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
            transcript: Transcript::default(),
            panel: Panel::Compose,
            permissions: VecDeque::new(),
            request: None,
            turn_started_at: None,
            status: "Opening session…".to_owned(),
            scroll: 0,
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
                transcript.finish();
                self.transcript = transcript;
                self.client = Some(client);
                self.active = account;
                self.keys[account] = key;
                self.panel = Panel::Compose;
                self.scroll = 0;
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
            self.permissions.push_back(Permission::from_frame(frame));
        } else if frame["method"] == "session/update" {
            let update = &frame["params"]["update"];
            if let Some(client) = self.client.as_mut() {
                client.update_config(update);
            }
            self.transcript.update(update);
        } else if let Some((id, kind)) = self.request
            && frame["id"].as_u64() == Some(id)
        {
            self.request = None;
            if kind == RequestKind::Prompt {
                self.turn_started_at = None;
                self.transcript.finish();
                self.permissions.clear();
            }
            if let Some(client) = self.client.as_mut() {
                client.update_config(&frame["result"]);
            }
            self.status = match frame["error"]["message"].as_str() {
                Some(error) => safe_text(error),
                None if frame["result"]["stopReason"] == "cancelled" => "Turn cancelled".to_owned(),
                None => String::new(),
            };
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

    async fn key(&mut self, key: KeyEvent) -> Result<bool> {
        let control_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if !self.permissions.is_empty() {
            if key.kind == KeyEventKind::Press
                && matches!(key.code, KeyCode::Char('y' | 'n') | KeyCode::Esc)
                && key.modifiers.is_empty()
                && let Some(permission) = self.permissions.pop_front()
                && let Some(client) = self.client.as_mut()
            {
                let option = match key.code {
                    KeyCode::Char('y') => permission.allow,
                    KeyCode::Char('n') => permission.deny,
                    _ => None,
                };
                client.respond(permission.id, option).await?;
            } else if control_c && let Some(client) = self.client.as_mut() {
                client.cancel().await?;
            }
            return Ok(false);
        }

        if let Panel::Pager { view, .. } = &mut self.panel {
            if view.handle_key_event(key) {
                self.panel = Panel::Compose;
            }
            return Ok(false);
        }

        if matches!(self.panel, Panel::Compose) {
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
        match key.code {
            KeyCode::PageUp => self.scroll = self.scroll.saturating_add(8),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(8),
            _ => {
                self.slash_selected = 0;
                // Leaving the menu with Esc keeps the typed draft. Editing
                // it opens the filtered menu again.
                if matches!(
                    key.code,
                    KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
                ) {
                    self.slash_hidden = false;
                }
                if let Some(prompt) = self.composer.key(key, self.request.is_none()) {
                    return self.submit(prompt).await;
                }
            }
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
            let id = client.prompt(&prompt).await?;
            self.request = Some((id, RequestKind::Prompt));
            self.turn_started_at = Some(std::time::Instant::now());
            self.status = String::new();
            self.composer.remember(&prompt);
            self.transcript.user(&prompt);
            self.scroll = 0;
        } else {
            self.composer.replace(&prompt);
            self.status = "Select an account to start a session".to_owned();
            self.panel = Panel::Accounts(self.account_cursor());
        }
        Ok(false)
    }

    async fn run_command(&mut self, command: BuiltIn, args: &str) -> Result<bool> {
        if !args.is_empty() && command != BuiltIn::Resume {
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
            BuiltIn::Resume if args.is_empty() => self.panel = Panel::Resume(String::new()),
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
