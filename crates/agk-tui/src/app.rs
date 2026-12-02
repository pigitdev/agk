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
use crate::composer::Composer;
use crate::terminal::Screen;
use crate::transcript::{Transcript, safe_text};
use crate::upstream::paste_burst::PasteBurst;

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
    ensure!(
        options.accounts.get(options.initial_account).is_some(),
        "The initial TUI account is unavailable"
    );
    let mut screen = Screen::open()?;
    let mut input = EventStream::new();
    let mut app = App::new(options, &connect);
    screen.terminal.draw(|frame| view::draw(frame, &app))?;

    if app.options.accounts[app.active].access == AccountAccess::MissingKey {
        app.panel = Panel::Accounts(app.account_cursor());
        app.status = "Select a configured account or enter an API key".to_owned();
    } else {
        let thread = app.options.thread.clone();
        app.open(app.active, thread.as_deref(), None).await;
    }

    loop {
        screen.terminal.draw(|frame| view::draw(frame, &app))?;
        let timer = if app.composer.active() {
            PasteBurst::recommended_flush_delay()
        } else {
            std::time::Duration::ZERO
        };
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
                    app.permissions.clear();
                    app.transcript.finish();
                    app.status = error.to_string();
                }
            },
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
    Modes(usize),
    Help,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Prompt,
    Configuration,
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
    active: usize,
    keys: Vec<Option<SecretString>>,
    client: Option<Client>,
    composer: Composer,
    transcript: Transcript,
    panel: Panel,
    permissions: VecDeque<Permission>,
    request: Option<(u64, RequestKind)>,
    status: String,
    scroll: u16,
}

impl<'a> App<'a> {
    fn new(options: Options, connect: &'a Connector<'a>) -> Self {
        Self {
            active: options.initial_account,
            keys: vec![None; options.accounts.len()],
            options,
            connect,
            client: None,
            composer: Composer::default(),
            transcript: Transcript::default(),
            panel: Panel::Compose,
            permissions: VecDeque::new(),
            request: None,
            status: "Opening session…".to_owned(),
            scroll: 0,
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
        }
    }

    async fn event(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => return self.key(key).await,
            Event::Paste(mut text) => {
                if self.permissions.is_empty() {
                    match &mut self.panel {
                        Panel::Key(input) => input.insert(text.trim()),
                        Panel::Compose => self.composer.explicit_paste(&text),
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

        match &mut self.panel {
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
            Panel::Modes(index) => {
                let Some(client) = self.client.as_mut() else {
                    self.panel = Panel::Compose;
                    return Ok(false);
                };
                let rows = client.choices("tools");
                match key.code {
                    KeyCode::Up => *index = index.saturating_sub(1),
                    KeyCode::Down => *index = (*index + 1).min(rows.len().saturating_sub(1)),
                    KeyCode::Esc => self.panel = Panel::Compose,
                    KeyCode::Enter => {
                        if let Some((value, _)) = rows.get(*index) {
                            let id = client.configure("tools", value.clone()).await?;
                            self.request = Some((id, RequestKind::Configuration));
                            self.panel = Panel::Compose;
                        }
                    }
                    _ => {}
                }
            }
            Panel::Help => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                    self.panel = Panel::Compose;
                }
            }
            Panel::Compose => match key.code {
                KeyCode::PageUp => self.scroll = self.scroll.saturating_add(8),
                KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(8),
                _ => {
                    if let Some(prompt) = self.composer.key(key, self.request.is_none()) {
                        return self.submit(prompt).await;
                    }
                }
            },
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
        }
        Ok(())
    }

    async fn submit(&mut self, prompt: String) -> Result<bool> {
        match prompt.trim() {
            "/quit" | "/exit" => return Ok(true),
            "/accounts" => self.panel = Panel::Accounts(self.account_cursor()),
            "/mode" if self.client.is_some() => self.panel = Panel::Modes(0),
            "/mode" => self.status = "Open a session to select a tool profile".to_owned(),
            "/help" => self.panel = Panel::Help,
            "/new" => {
                self.open(self.active, None, None).await;
            }
            text if text.starts_with("/resume ") => {
                self.open(self.active, Some(text["/resume ".len()..].trim()), None)
                    .await;
            }
            _ => {
                if let Some(client) = self.client.as_mut() {
                    let id = client.prompt(&prompt).await?;
                    self.request = Some((id, RequestKind::Prompt));
                    self.status = String::new();
                    self.composer.remember(&prompt);
                    self.transcript.user(&prompt);
                    self.scroll = 0;
                } else {
                    self.status = "Select an account to start a session".to_owned();
                    self.panel = Panel::Accounts(self.account_cursor());
                }
            }
        }
        Ok(false)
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
