use std::collections::{HashMap, VecDeque};
use std::future::pending;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::{FutureExt, StreamExt};
use ratatui::layout::Rect;
use serde_json::{Value, json};
use snout_agent::plan::{PLAN_DRAFT_STATUS_EVENT, PLAN_RUN_STATUS_EVENT, PLAN_STARTED_EVENT};
use snout_core::stream::{SESSION_COMPACT_REQUEST, SESSION_GOAL_EVENT, session_title_preview};
use snout_primitives::SecretString;
use tokio::io::DuplexStream;

use crate::accounts::{Account, AccountAccess, AccountStore, KeyChecker, KeyEntry, ProviderKind};
use crate::acp::{Client, STEER_NOTIFICATION};
use crate::bindings::Action;
use crate::composer::{Composer, paste_burst::PasteBurst};
use crate::machines::{LocalMachine, Machine, MachineChecker, MachineStore, SshHostOption};
use crate::terminal::Screen;
use crate::text::safe_text;
use crate::theme::Theme;
use crate::transcript::{Transcript, pager::PagerView, viewport::Viewport};

use self::account_panels::Accounts;
use self::attachments::{FileMention, Image, Tray};
use self::choice_panels::{Catalog, CopyReply, Queue, Settings, Themes};
use self::commands::{BuiltIn, slash_query};
use self::followups::{FollowUps, PromptDraft};
use self::models::{ModelActivity, ModelChoice, ModelHistory, ModelPicker, ModelRow};
use self::notice::{Flash, Notice};
use self::permission::Permission;
use self::picker::Picker;
use self::sessions::Sessions;
use self::tray::TrayAction;

mod account_form;
mod account_panels;
mod analytics;
pub(crate) mod attachments;
mod choice_panels;
mod command_list;
mod commands;
mod followups;
mod footer_hint;
mod goal;
#[cfg(test)]
mod goal_tests;
mod header;
mod input;
mod layout;
mod machine_checks;
mod machine_form;
mod machine_panels;
mod mentions;
pub(crate) mod models;
mod notice;
mod permission;
mod picker;
mod plan_drafts;
mod plan_runs;
mod planning;
#[cfg(test)]
mod planning_tests;
pub(crate) mod plans;
mod pointer;
mod search;
mod selecting;
pub(crate) mod sessions;
mod shipping;
pub(crate) mod status;
mod status_line;
mod status_panel;
mod testing;
mod text_panel;
mod tray;
mod usage_panel;
pub(crate) mod view;
pub(crate) mod workflows;

/// ACP workspace and credential metadata for an interactive terminal.
pub struct Options {
    pub workspace: PathBuf,
    pub thread: Option<String>,
    pub accounts: Vec<Account>,
    pub initial_account: usize,
    /// Where Snout saves keys when this computer has no system keyring, such
    /// as a server reached over SSH. `None` when keys go to the keyring.
    pub key_file: Option<PathBuf>,
    /// Asks a provider whether it accepts a key before Snout saves it.
    pub check_key: Option<Box<KeyChecker>>,
    /// The APIs `/accounts` can add accounts for. Empty hides adding.
    pub providers: Vec<ProviderKind>,
    /// This computer's hardware and power summary, shown under `HERE` in `/machines`.
    pub local_machine: LocalMachine,
    /// Saved SSH machines shown in `/machines`.
    pub machines: Vec<Machine>,
    /// Host aliases read from `~/.ssh/config` for tab completion in `/machines`.
    pub ssh_hosts: Vec<SshHostOption>,
    /// Runs a read-only SSH check against `(host, folder)`.
    pub check_machine: Option<Box<MachineChecker>>,
    /// Why the saved machines couldn't be read. `/machines` shows it, and
    /// nothing is saved over the file until it is fixed.
    pub machines_problem: Option<String>,
    /// Reads this computer's power and specs again each time `/machines`
    /// opens, so the battery rule sees a laptop that was just unplugged.
    pub refresh_local_machine: Option<Box<dyn Fn() -> LocalMachine>>,
}

type Connector<'a> = dyn Fn(usize, Option<SecretString>) -> Result<DuplexStream> + 'a;
type KeyStore<'a> = dyn Fn(usize, &SecretString) -> Result<()> + 'a;
type ModelObserver<'a> = dyn Fn(&str, ModelActivity) -> Result<Option<ModelHistory>> + 'a;

#[derive(Default)]
struct ModelPreferences<'a> {
    history: ModelHistory,
    observe: Option<&'a ModelObserver<'a>>,
}

/// Host-provided appearance and persistence for the terminal.
#[derive(Default)]
pub struct AppearancePreferences<'a> {
    pub status_line: workflows::StatusLinePreferences<'a>,
    pub theme: Theme,
    pub save_theme: Option<&'a dyn Fn(Theme) -> Result<()>>,
    /// The share of the screen the side pane was last dragged to.
    pub side_pane_share: Option<f64>,
    /// Saves the share when the person drags the divider.
    pub save_side_pane_share: Option<&'a dyn Fn(f64) -> Result<()>>,
    /// Leave terminal mouse events to the terminal emulator.
    pub no_mouse: bool,
    /// Ring the terminal bell when Snout needs attention while unfocused.
    pub notify_when_unfocused: bool,
    /// Snout runs over SSH, where the system clipboard is the remote
    /// machine's, so copies ask the terminal to copy instead.
    pub remote_clipboard: bool,
    pub prompt_history: PromptHistory<'a>,
    /// Commands run before, so the command list can lead with the ones used most.
    pub command_history: CommandHistory<'a>,
    /// Saves accounts added, edited or removed in `/accounts`.
    pub account_store: Option<&'a dyn AccountStore>,
    /// Saves machines added, edited or removed in `/machines`.
    pub machine_store: Option<&'a dyn MachineStore>,
    /// Optional host notice for the selected model and the models offered by the picker.
    pub model_notice: Option<&'a ModelNotice<'a>>,
}

pub type ModelNotice<'a> = dyn Fn(usize, &str, &[String]) -> Option<String> + 'a;

/// Prompt recall and storage supplied by the host for this workspace.
#[derive(Default)]
pub struct PromptHistory<'a> {
    pub entries: Vec<String>,
    pub record: Option<&'a PromptHistoryStore<'a>>,
}

pub type PromptHistoryStore<'a> = dyn Fn(&str) -> Result<()> + 'a;

/// How often each command was run, kept by the host across sessions.
#[derive(Default)]
pub struct CommandHistory<'a> {
    /// Least recently used first.
    pub entries: Vec<CommandUse>,
    /// Called with a command's name, such as `/model`, each time it runs.
    pub record: Option<&'a CommandHistoryStore<'a>>,
}

/// One command and the number of times it was run.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandUse {
    pub name: String,
    pub count: u32,
}

impl CommandUse {
    /// Count one more run of `name` and move it to the end, keeping at most
    /// `limit` commands.
    pub fn record(entries: &mut Vec<Self>, name: &str, limit: usize) {
        let count = entries
            .iter()
            .position(|entry| entry.name == name)
            .map_or(0, |index| entries.remove(index).count);
        entries.push(Self {
            name: name.to_owned(),
            count: count.saturating_add(1),
        });
        let extra = entries.len().saturating_sub(limit);
        entries.drain(..extra);
    }
}

pub type CommandHistoryStore<'a> = dyn Fn(&str) -> Result<()> + 'a;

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
    run_observed(
        options,
        &connect,
        &on_config,
        None,
        ModelPreferences::default(),
        AppearancePreferences::default(),
    )
    .await
}

/// Run with host-owned storage for keys explicitly entered in the account picker.
pub async fn run_with_key_store(
    options: Options,
    connect: impl Fn(usize, Option<SecretString>) -> Result<DuplexStream>,
    on_config: impl Fn(&[Value]) -> Result<()>,
    save_key: impl Fn(usize, &SecretString) -> Result<()>,
) -> Result<()> {
    run_observed(
        options,
        &connect,
        &on_config,
        Some(&save_key),
        ModelPreferences::default(),
        AppearancePreferences::default(),
    )
    .await
}

/// Run with host-owned credential storage and model usage preferences.
pub async fn run_with_model_history(
    options: Options,
    connect: impl Fn(usize, Option<SecretString>) -> Result<DuplexStream>,
    on_config: impl Fn(&[Value]) -> Result<()>,
    save_key: impl Fn(usize, &SecretString) -> Result<()>,
    history: ModelHistory,
    observe_model: impl Fn(&str, ModelActivity) -> Result<Option<ModelHistory>>,
) -> Result<()> {
    run_with_preferences(
        options,
        connect,
        on_config,
        save_key,
        history,
        observe_model,
        workflows::StatusLinePreferences::default(),
    )
    .await
}

/// Run an interactive terminal with host-owned model and status line preferences.
pub async fn run_with_preferences(
    options: Options,
    connect: impl Fn(usize, Option<SecretString>) -> Result<DuplexStream>,
    on_config: impl Fn(&[Value]) -> Result<()>,
    save_key: impl Fn(usize, &SecretString) -> Result<()>,
    history: ModelHistory,
    observe_model: impl Fn(&str, ModelActivity) -> Result<Option<ModelHistory>>,
    status_line: workflows::StatusLinePreferences<'_>,
) -> Result<()> {
    run_with_appearance(
        options,
        connect,
        on_config,
        save_key,
        history,
        observe_model,
        AppearancePreferences {
            status_line,
            ..AppearancePreferences::default()
        },
    )
    .await
}

/// Run an interactive terminal with host-owned appearance and model preferences.
pub async fn run_with_appearance(
    options: Options,
    connect: impl Fn(usize, Option<SecretString>) -> Result<DuplexStream>,
    on_config: impl Fn(&[Value]) -> Result<()>,
    save_key: impl Fn(usize, &SecretString) -> Result<()>,
    history: ModelHistory,
    observe_model: impl Fn(&str, ModelActivity) -> Result<Option<ModelHistory>>,
    appearance: AppearancePreferences<'_>,
) -> Result<()> {
    let models = ModelPreferences {
        history,
        observe: Some(&observe_model),
    };
    run_observed(
        options,
        &connect,
        &on_config,
        Some(&save_key),
        models,
        appearance,
    )
    .await
}

async fn run_observed(
    options: Options,
    connect: &Connector<'_>,
    on_config: &dyn Fn(&[Value]) -> Result<()>,
    save_key: Option<&KeyStore<'_>>,
    models: ModelPreferences<'_>,
    appearance: AppearancePreferences<'_>,
) -> Result<()> {
    ensure!(
        options.accounts.get(options.initial_account).is_some(),
        "The initial TUI account is unavailable"
    );
    let mut screen = Screen::open(!appearance.no_mouse)?;
    let mut input = EventStream::new();
    let mut app = App::new(options, connect, on_config, save_key, models);
    app.status_line = appearance.status_line;
    app.theme = appearance.theme;
    app.save_theme = appearance.save_theme;
    app.plans.width_share = appearance.side_pane_share;
    app.save_side_pane_share = appearance.save_side_pane_share;
    app.composer.load_history(appearance.prompt_history.entries);
    app.record_prompt = appearance.prompt_history.record;
    app.command_uses = appearance.command_history.entries;
    app.account_store = appearance.account_store;
    app.machine_store = appearance.machine_store;
    app.record_command = appearance.command_history.record;
    app.notify_when_unfocused = appearance.notify_when_unfocused;
    app.clipboard = crate::clipboard::Clipboard::start(appearance.remote_clipboard);
    screen.draw_linked(|frame, links| view::draw(frame, &mut app, links))?;

    if app.options.accounts[app.active].access == AccountAccess::MissingKey {
        app.open_accounts();
        app.status = "Select a configured account or enter an API key".to_owned();
    } else {
        let thread = app.options.thread.clone();
        app.open(app.active, thread.as_deref(), None).await;
    }

    let mut model_notice_tick = tokio::time::interval(Duration::from_secs(2));
    model_notice_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let mention = matches!(app.panel, Panel::Compose)
            .then(|| app.composer.file_mention().map(|(_, query)| query))
            .flatten();
        app.mentions.update(&app.options.workspace, mention);
        if std::mem::take(&mut app.clear_screen) {
            screen.clear()?;
        }
        if std::mem::take(&mut app.attention_pending) && !app.focused {
            screen.bell()?;
        }
        screen.title(&app.terminal_title())?;
        screen.draw_linked(|frame, links| view::draw(frame, &mut app, links))?;
        app.copy_drawn_selection();
        if app.follow_up_ready() {
            if app.send_next_follow_up().await? {
                break;
            }
            continue;
        }
        let timer = if app.composer.active() {
            PasteBurst::recommended_flush_delay()
        } else {
            std::time::Duration::ZERO
        };
        let working = (app.is_turn() || app.plans.animating())
            && app.permissions.is_empty()
            && matches!(app.panel, Panel::Compose);
        let quit_deadline = app.quit_deadline;
        let flash_deadline = app.flash.as_ref().map(|flash| flash.expires);
        let mode_deadline = app.mode_flash;
        let welcome_deadline = app.welcome_next_tip;
        tokio::select! {
            event = input.next() => match event.transpose()? {
                Some(Event::Key(key)) if key.kind == KeyEventKind::Press
                    && Action::Editor.matches(key)
                    && matches!(app.panel, Panel::Compose) && app.permissions.is_empty() => {
                    app.composer.finish_paste();
                    let draft = app.composer.text().to_owned();
                    let workspace = app.options.workspace.clone();
                    drop(input);
                    screen.relinquish();
                    let edited = tokio::task::spawn_blocking(move || crate::composer::external::edit(&draft, &workspace))
                        .await.map_err(anyhow::Error::from).and_then(|result| result);
                    screen.resume()?;
                    input = EventStream::new();
                    match edited {
                        Ok(draft) => app.composer.edit_draft(&draft),
                        Err(error) => app.show_notice(Notice::error(&error.to_string())),
                    }
                },
                #[cfg(unix)]
                Some(Event::Key(key)) if key.kind == KeyEventKind::Press
                    && Action::Suspend.matches(key) => {
                    drop(input);
                    let suspended = screen.with_cooked_terminal(|| {
                        signal_hook::low_level::raise(signal_hook::consts::SIGTSTP)?;
                        Ok(())
                    })?;
                    input = EventStream::new();
                    if let Err(error) = suspended {
                        app.show_notice(Notice::error(&error.to_string()));
                    }
                },
                Some(event) => {
                    if app.event(event).await? {
                        break;
                    }
                    app.plan_upkeep().await;
                    if let Some((ship, text)) = app.pending_edit_ship.take() {
                        let workspace = app.options.workspace.clone();
                        let draft = text.clone();
                        drop(input);
                        screen.relinquish();
                        let edited = tokio::task::spawn_blocking(move || {
                            crate::composer::external::edit(&draft, &workspace)
                        })
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result);
                        screen.resume()?;
                        input = EventStream::new();
                        match edited {
                            Ok(after) => app.ship_edited(ship, &text, &after).await?,
                            Err(error) => app.show_notice(Notice::error(&error.to_string())),
                        }
                    }
                    if let Some(path) = app.pending_edit_file.take() {
                        let workspace = app.options.workspace.clone();
                        let recipes = path.ends_with(snout_agent::recipes::RECIPES_FILE);
                        let before = std::fs::metadata(&path)
                            .and_then(|file| file.modified())
                            .ok();
                        drop(input);
                        screen.relinquish();
                        let edited = tokio::task::spawn_blocking(move || {
                            crate::composer::external::edit_file(&path, &workspace)
                        })
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result);
                        screen.resume()?;
                        input = EventStream::new();
                        app.plans.refresh(&app.options.workspace);
                        if let Err(error) = edited {
                            app.show_notice(Notice::error(&error.to_string()));
                        } else if recipes {
                            app.recipes_edited(before).await;
                        }
                    }
                },
                None => break,
            },
            frame = async {
                match app.client.as_mut() {
                    Some(client) => client.receive().await,
                    None => pending().await,
                }
            } => {
                app.receive_batch(frame);
                app.plan_upkeep().await;
            },
            scanned = async {
                match app.mentions.scan.as_mut() {
                    Some(scan) => scan.await,
                    None => pending().await,
                }
            } => app.mentions.loaded(scanned.unwrap_or_default()),
            copied = app.clipboard.next(), if app.clipboard.is_copying() => app.copied(copied),
            // A selection drag held past an edge scrolls a row a frame.
            () = tokio::time::sleep(status::FRAME_INTERVAL), if app.edge_scrolling() => {
                app.edge_scroll();
            },
            checked = app.machine_checks.next(), if !app.machine_checks.is_idle() => {
                app.machine_checked(checked);
            },
            _ = model_notice_tick.tick(), if appearance.model_notice.is_some() => {
                if app.notice.is_none()
                    && matches!(app.panel, Panel::Compose)
                    && !app.is_turn()
                    && let (Some(notice), Some(client)) = (appearance.model_notice, &app.client)
                    && !client.model.is_empty()
                {
                    let choices: Vec<_> = ModelChoice::from_options(client.choices("model"))
                        .into_iter().map(|choice| choice.id).collect();
                    if let Some(message) = notice(app.active, &client.model, &choices) {
                        app.show_notice(Notice::info(message));
                    }
                }
            },
            () = tokio::time::sleep(status::frame_interval()), if working => {},
            // Turns a running square on or off when nothing else redraws.
            () = tokio::time::sleep(plans::until_blink()),
                if app.plans.blinking() && app.permissions.is_empty() => {},
            // Turns the tab title's glyph when nothing else wakes the loop,
            // such as with a panel open or colour off.
            () = tokio::time::sleep(status::TITLE_FRAME),
                if app.is_turn() && app.permissions.is_empty() => {},
            () = tokio::time::sleep_until(welcome_deadline.into()), if app.transcript.is_empty() => {
                app.welcome_tip = app.welcome_tip.wrapping_add(1);
                app.welcome_next_tip = Instant::now() + Duration::from_secs(9);
            },
            () = tokio::time::sleep(timer), if !timer.is_zero() => app.composer.tick(),
            () = async {
                if let Some(deadline) = quit_deadline {
                    tokio::time::sleep_until(deadline.into()).await;
                }
            }, if quit_deadline.is_some() => app.quit_deadline = None,
            () = async {
                if let Some(deadline) = flash_deadline {
                    tokio::time::sleep_until(deadline.into()).await;
                }
            }, if flash_deadline.is_some() => app.flash = None,
            () = async {
                if let Some(deadline) = mode_deadline {
                    tokio::time::sleep_until(deadline.into()).await;
                }
            }, if mode_deadline.is_some() => app.mode_flash = None,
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
    Accounts(Accounts),
    Region(account_panels::Regions),
    AddAccount(account_form::AddProvider),
    AccountForm(Box<account_form::AccountForm>),
    Machines(machine_panels::Machines),
    MachineForm(Box<machine_form::MachineForm>),
    Key(KeyEntry),
    Settings(Settings),
    Models(ModelPicker),
    Usage(usage_panel::UsagePanel),
    Status,
    Theme(Themes),
    Test(testing::TestPanel),
    Statusline(workflows::StatusLinePanel),
    TextCommand(text_panel::TextCommand),
    Copy(CopyReply),
    Queue(Queue),
    Catalog(Catalog),
    Resume(text_panel::TextPanel),
    Sessions(Sessions),
    Attach(attachments::AttachmentPanel),
    /// An attachment opened from the tray with ⏎, read in the pager.
    Preview {
        title: String,
        body: Vec<String>,
    },
    Help(PagerView),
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
        if query.trim().is_empty() {
            return items.iter().collect();
        }
        let query = search::Query::new(query);
        let mut matches: Vec<_> = items
            .iter()
            .filter_map(|item| {
                Some((
                    query.score(&[
                        (&item.id, 300),
                        (item.name.as_deref().unwrap_or_default(), 300),
                        (item.server.as_deref().unwrap_or_default(), 100),
                        (&item.description, 0),
                    ])?,
                    item,
                ))
            })
            .collect();
        matches.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        matches.into_iter().map(|(_, item)| item).collect()
    }
}

#[derive(Clone, Copy)]
enum Setting {
    Permissions,
    Effort,
}

impl Setting {
    fn key(self) -> &'static str {
        match self {
            Self::Permissions => "tools",
            Self::Effort => "effort",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Permissions => "Permission mode",
            Self::Effort => "Reasoning effort",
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
    SavedSessionEdit,
    Compact,
}

#[derive(Clone, PartialEq, Eq)]
enum TranscriptClick {
    Tool(String),
    Latest,
    Plan(crate::transcript::PlanButton),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerPanel {
    Account,
    Region,
    Provider,
    Machine,
    Setting,
    Catalog,
    Session,
    Queue,
    Copy,
    Theme,
    Test,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuClick {
    Slash(usize),
    Picker(PickerPanel, usize),
    Attachment(usize),
    Mention(usize),
    Welcome(usize),
}

impl MenuClick {
    fn rows(panel: PickerPanel) -> impl Fn(usize) -> Self {
        move |row| Self::Picker(panel, row)
    }
}

impl Panel {
    fn picker(&mut self, kind: PickerPanel) -> Option<&mut Picker> {
        match (self, kind) {
            (Self::Catalog(panel), PickerPanel::Catalog) => Some(&mut panel.picker),
            (Self::Settings(panel), PickerPanel::Setting) => Some(&mut panel.picker),
            (Self::Sessions(panel), PickerPanel::Session) => Some(&mut panel.picker),
            (Self::Copy(panel), PickerPanel::Copy) => Some(&mut panel.picker),
            (Self::Accounts(panel), PickerPanel::Account) => Some(&mut panel.picker),
            (Self::Region(panel), PickerPanel::Region) => Some(&mut panel.picker),
            (Self::AddAccount(panel), PickerPanel::Provider) => Some(&mut panel.picker),
            (Self::Machines(panel), PickerPanel::Machine) => Some(&mut panel.picker),
            (Self::Theme(panel), PickerPanel::Theme) => Some(&mut panel.picker),
            (Self::Test(panel), PickerPanel::Test) => Some(&mut panel.picker),
            (Self::Queue(panel), PickerPanel::Queue) => Some(&mut panel.picker),
            _ => None,
        }
    }
}

struct App<'a> {
    options: Options,
    connect: &'a Connector<'a>,
    on_config: &'a dyn Fn(&[Value]) -> Result<()>,
    active: usize,
    keys: Vec<Option<SecretString>>,
    save_key: Option<&'a KeyStore<'a>>,
    models: ModelPreferences<'a>,
    status_line: workflows::StatusLinePreferences<'a>,
    theme: Theme,
    save_theme: Option<&'a dyn Fn(Theme) -> Result<()>>,
    save_side_pane_share: Option<&'a dyn Fn(f64) -> Result<()>>,
    record_prompt: Option<&'a PromptHistoryStore<'a>>,
    command_uses: Vec<CommandUse>,
    record_command: Option<&'a CommandHistoryStore<'a>>,
    account_store: Option<&'a dyn AccountStore>,
    machine_store: Option<&'a dyn MachineStore>,
    client: Option<Client>,
    composer: Composer,
    mentions: mentions::Mentions,
    /// `/machines` checks running beside the event loop.
    machine_checks: machine_checks::MachineChecks,
    /// The draft's attachments, numbered in the order they were added.
    tray: Tray,
    /// Set while the tray has focus and the draft is dimmed.
    tray_focus: Option<tray::TrayFocus>,
    /// What blocked the last send, so the footer says "Nothing sent" only
    /// after a send was refused, and only while the same attachments block.
    refused_send: Option<Vec<(usize, attachments::Blocked)>>,
    sent_prompt: Option<SentPrompt>,
    retry_prompt: Option<PromptDraft>,
    followups: FollowUps,
    parked_followups: HashMap<String, FollowUps>,
    transcript: Transcript,
    panel: Panel,
    permissions: VecDeque<Permission>,
    request: Option<(u64, RequestKind)>,
    /// Setting or clearing the goal, until Snout answers.
    goal_request: Option<u64>,
    /// Planning on or off, or starting the draft, until Snout answers.
    planning_request: Option<(u64, planning::PlanningAsk)>,
    welcome_request: Option<u64>,
    welcome_sessions: Sessions,
    welcome_tip: usize,
    welcome_next_tip: Instant,
    turn_started_at: Option<std::time::Instant>,
    turn_usage_baseline: snout_core::Usage,
    branch: Option<String>,
    workspace_label: String,
    /// [`Options::key_file`] as the person reads it, with `~` for home.
    key_file: Option<String>,
    summary: status::LiveSummary,
    status: String,
    flash: Option<Flash>,
    mode_flash: Option<Instant>,
    focused: bool,
    notify_when_unfocused: bool,
    attention_pending: bool,
    notice: Option<Notice>,
    quit_deadline: Option<Instant>,
    clear_screen: bool,
    scroll: Viewport,
    plans: plans::PlanPane,
    side_pane_area: Rect,
    divider_area: Rect,
    pane_pointer: pointer::Pointer<plans::PaneClick>,
    pending_edit_file: Option<PathBuf>,
    /// A pull request to edit in the person's editor: its ship, and its
    /// title and body.
    pending_edit_ship: Option<(String, String)>,
    transcript_area: Rect,
    /// The conversation row on the top row of `transcript_area`.
    transcript_first: usize,
    /// The selection in the conversation.
    selector: crate::selection::Selector,
    /// The entry the conversation's selection started in and its first
    /// row then, so the selection moves when rows above it change.
    selection_base: Option<(usize, usize)>,
    /// The view followed new output before the selection held it still.
    selection_followed: bool,
    clipboard: crate::clipboard::Clipboard,
    composer_area: Rect,
    transcript_hits: Vec<(Rect, TranscriptClick)>,
    transcript_pointer: pointer::Pointer<TranscriptClick>,
    menu_hits: Vec<(Rect, MenuClick)>,
    menu_pointer: pointer::Pointer<MenuClick>,
    slash_selected: usize,
    slash_hidden: bool,
    /// The draft Ctrl+P set aside to open the command list; it comes back
    /// when the list closes.
    stashed_draft: Option<String>,
}

const QUIT_CONFIRMATION: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptSource {
    Composer,
    Queue,
}

struct SentPrompt {
    draft: PromptDraft,
    source: PromptSource,
}

fn confirm_quit(deadline: &mut Option<Instant>, now: Instant) -> bool {
    deadline
        .replace(now + QUIT_CONFIRMATION)
        .is_some_and(|previous| now < previous)
}

/// Why a send was blocked, as the footer says it.
#[derive(Debug)]
struct BlockedSend(String);

impl std::fmt::Display for BlockedSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BlockedSend {}

fn nothing_sent_message(blocked: usize) -> String {
    let noun = if blocked == 1 {
        "attachment"
    } else {
        "attachments"
    };
    format!("Nothing sent: {blocked} {noun} can’t go")
}

/// What went with a sent message, as the transcript lists it under the text.
fn attachment_names(draft: &PromptDraft) -> Vec<String> {
    draft
        .tray
        .items
        .iter()
        .map(|attachment| attachment.name().to_owned())
        .collect()
}

impl<'a> App<'a> {
    fn new(
        options: Options,
        connect: &'a Connector<'a>,
        on_config: &'a dyn Fn(&[Value]) -> Result<()>,
        save_key: Option<&'a KeyStore<'a>>,
        models: ModelPreferences<'a>,
    ) -> Self {
        let mut plans = plans::PlanPane::default();
        plans.refresh(&options.workspace);
        Self {
            active: options.initial_account,
            keys: vec![None; options.accounts.len()],
            branch: header::branch(&options.workspace),
            workspace_label: header::workspace_label(&options.workspace),
            key_file: options.key_file.as_deref().map(header::workspace_label),
            save_key,
            models,
            status_line: workflows::StatusLinePreferences::default(),
            theme: Theme::default(),
            save_theme: None,
            save_side_pane_share: None,
            record_prompt: None,
            command_uses: Vec::new(),
            record_command: None,
            account_store: None,
            machine_store: None,
            options,
            connect,
            on_config,
            client: None,
            composer: Composer::default(),
            mentions: mentions::Mentions::default(),
            machine_checks: machine_checks::MachineChecks::default(),
            tray: Tray::default(),
            tray_focus: None,
            refused_send: None,
            sent_prompt: None,
            retry_prompt: None,
            followups: FollowUps::default(),
            parked_followups: HashMap::new(),
            transcript: Transcript::default(),
            panel: Panel::Compose,
            permissions: VecDeque::new(),
            request: None,
            goal_request: None,
            planning_request: None,
            welcome_request: None,
            welcome_sessions: Sessions::default(),
            welcome_tip: 0,
            welcome_next_tip: Instant::now() + Duration::from_secs(9),
            turn_started_at: None,
            turn_usage_baseline: snout_core::Usage::default(),
            summary: status::LiveSummary::default(),
            status: "Opening session…".to_owned(),
            flash: None,
            mode_flash: None,
            focused: true,
            notify_when_unfocused: false,
            attention_pending: false,
            notice: None,
            quit_deadline: None,
            clear_screen: false,
            scroll: Viewport::default(),
            plans,
            side_pane_area: Rect::ZERO,
            divider_area: Rect::ZERO,
            pane_pointer: pointer::Pointer::default(),
            pending_edit_file: None,
            pending_edit_ship: None,
            transcript_area: Rect::ZERO,
            transcript_first: 0,
            selector: crate::selection::Selector::default(),
            selection_base: None,
            selection_followed: false,
            clipboard: crate::clipboard::Clipboard::default(),
            composer_area: Rect::ZERO,
            transcript_hits: Vec::new(),
            transcript_pointer: pointer::Pointer::default(),
            menu_hits: Vec::new(),
            menu_pointer: pointer::Pointer::default(),
            slash_selected: 0,
            slash_hidden: false,
            stashed_draft: None,
        }
    }

    async fn open(
        &mut self,
        account: usize,
        thread: Option<&str>,
        key: Option<SecretString>,
    ) -> bool {
        let key = key.or_else(|| self.keys[account].clone());
        let mut transcript = Transcript::in_workspace(self.options.workspace.clone());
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
            Ok(mut client) => {
                transcript.end_turn(false);
                self.switch_follow_ups(&client.session);
                self.transcript = transcript;
                self.welcome_request = if self.transcript.is_empty() {
                    client
                        .list_sessions(&self.options.workspace, None)
                        .await
                        .ok()
                } else {
                    None
                };
                self.welcome_sessions = Sessions::default();
                self.welcome_tip = 0;
                self.welcome_next_tip = Instant::now() + Duration::from_secs(9);
                self.client = Some(client);
                self.active = account;
                self.keys[account] = key;
                self.panel = Panel::Compose;
                self.scroll = Viewport::default();
                self.transcript_pointer.reset();
                self.summary.clear();
                self.retry_prompt = None;
                self.notice = None;
                self.status = String::new();
                self.options.thread = None;
                self.plans.refresh(&self.options.workspace);
                self.record_model(ModelActivity::Selected);
                true
            }
            Err(error) => {
                self.show_notice(Notice::error(&error.to_string()));
                false
            }
        }
    }

    fn is_turn(&self) -> bool {
        self.request
            .is_some_and(|(_, kind)| kind == RequestKind::Prompt)
    }

    async fn open_saved_session(&mut self, id: &str, model: &str) {
        let account = self.account_for_model(model).unwrap_or(self.active);
        if self.options.accounts[account].access == AccountAccess::MissingKey
            && self.keys[account].is_none()
        {
            self.flash(format!(
                "Configure {} in /accounts to open this session",
                self.options.accounts[account].name
            ));
        } else {
            self.open(account, Some(id), None).await;
        }
    }

    async fn edit_saved_session(&mut self, target: &str, title: Option<&str>) -> Result<()> {
        let Some(client) = &mut self.client else {
            return Ok(());
        };
        let action = if title.is_some() { "rename" } else { "delete" };
        let id = client.request(
            "_io.github.pigitdev.snout/session/manageSaved",
            json!({"sessionId":client.session,"targetSessionId":target,"action":action,"title":title}),
        ).await?;
        self.request = Some((id, RequestKind::SavedSessionEdit));
        Ok(())
    }

    fn remember_prompt(&mut self, text: &str) {
        self.composer.remember(text);
        if let Some(record) = self.record_prompt
            && let Err(error) = record(text)
        {
            self.show_notice(Notice::warning(&format!(
                "Could not save prompt history: {error}"
            )));
        }
    }

    fn flash(&mut self, message: impl Into<String>) {
        self.flash = Some(Flash::new(message));
    }

    fn show_notice(&mut self, notice: Notice) {
        self.transcript
            .notice(&notice.text, &notice.detail, notice.warning);
        self.notice = Some(notice);
    }

    fn attention(&mut self) {
        self.attention_pending |= self.notify_when_unfocused && !self.focused;
    }

    /// The terminal tab's title. Its state leads, as a narrow tab cuts the
    /// end: a turning glyph while a turn runs, △ while an approval waits.
    fn terminal_title(&self) -> String {
        let mut title = String::new();
        if !self.permissions.is_empty() {
            title.push_str("△ ");
        } else if self.is_turn() {
            let elapsed = self
                .turn_started_at
                .map(|started| started.elapsed())
                .unwrap_or_default();
            title.push(status::title_spinner(elapsed));
            title.push(' ');
        }
        title.push_str("Snout");
        if let Some(client) = &self.client {
            let name = client.title.as_deref().unwrap_or(&client.session);
            title.push_str(" · ");
            title.push_str(&crate::surface::fit(
                &safe_text(name).replace(['\n', '\t'], " "),
                80,
            ));
        }
        if !self.permissions.is_empty() {
            title.push_str(" · Approval needed");
        }
        title
    }

    fn apply_configuration(&mut self, configuration: &Value) {
        if let Some(client) = self.client.as_mut() {
            let previous = client.selected("tools").cloned();
            client.update_config(configuration);
            client.update_config_usage(configuration);
            if previous.as_ref() != client.selected("tools") {
                self.mode_flash = Some(Instant::now() + Duration::from_millis(700));
            }
        }
    }

    fn attach_mention(&mut self, selected: usize) {
        let Some(path) = self.mentions.choices.get(selected) else {
            return;
        };
        let Some((range, _)) = self.composer.file_mention() else {
            return;
        };
        match FileMention::new(&self.options.workspace, path) {
            Ok(file) if self.tray.items.iter().any(|held| matches!(held, attachments::Attachment::File(existing) if existing == &file)) => {
                self.composer.remove_file_mention(range)
            }
            Ok(file) => {
                self.attach_file(file);
                self.composer.remove_file_mention(range);
            }
            Err(error) => self.show_notice(Notice::error(&error.to_string())),
        }
        self.mentions.dismiss();
    }

    fn mention_key(&mut self, key: KeyEvent) -> bool {
        if self.mentions.query.is_none() || key.modifiers != KeyModifiers::NONE {
            return false;
        }
        match key.code {
            KeyCode::Esc => self.mentions.dismiss(),
            KeyCode::Up => self.mentions.selected = self.mentions.selected.saturating_sub(1),
            KeyCode::Down => {
                self.mentions.selected =
                    (self.mentions.selected + 1).min(self.mentions.choices.len().saturating_sub(1))
            }
            KeyCode::Tab | KeyCode::Enter
                if key.kind == KeyEventKind::Press && !self.mentions.choices.is_empty() =>
            {
                self.attach_mention(self.mentions.selected)
            }
            _ => return false,
        }
        true
    }

    fn displayed_theme(&self) -> Theme {
        match self.panel {
            Panel::Theme(ref panel) => panel.preview(),
            _ => self.theme,
        }
    }

    fn apply_theme(&mut self, theme: Theme) {
        if let Some(save) = self.save_theme
            && let Err(error) = save(theme)
        {
            self.show_notice(Notice::error(&format!("Could not save the theme: {error}")));
            return;
        }
        self.theme = theme;
        self.panel = Panel::Compose;
    }

    fn receive_batch(&mut self, first: Result<Value>) {
        const MAX_FRAMES_PER_DRAW: usize = 64;
        let mut next = Some(first);
        for index in 0..MAX_FRAMES_PER_DRAW {
            match next.take() {
                Some(Ok(frame)) => self.receive(&frame),
                Some(Err(error)) => {
                    self.disconnected(error);
                    return;
                }
                None => return,
            }
            if index + 1 < MAX_FRAMES_PER_DRAW
                && let Some(client) = self.client.as_mut()
            {
                // Only poll ready data. Client keeps partial frame bytes across a pending poll.
                next = client.receive().now_or_never();
            }
        }
    }

    fn disconnected(&mut self, error: anyhow::Error) {
        self.request = None;
        self.plans.connection_lost(&error.to_string());
        self.permissions.clear();
        self.summary.clear();
        self.transcript.end_turn(false);
        self.followups.finish_turn(false);
        if let Some(sent) = self.sent_prompt.take()
            && sent.source == PromptSource::Queue
        {
            self.followups.queued.push_front(sent.draft);
            self.followups.paused = true;
        }
        self.show_notice(Notice::error(&error.to_string()));
        self.summarize_turn();
        self.client = None;
    }

    fn session_usage(&self) -> snout_core::Usage {
        self.client
            .as_ref()
            .and_then(|client| client.usage.as_ref())
            .map_or_else(snout_core::Usage::default, |usage| {
                usage.turns.merge(usage.compaction)
            })
    }

    /// Tokens sent and received since the current turn began.
    fn turn_tokens(&self) -> (u64, u64) {
        let now = self.session_usage();
        let before = self.turn_usage_baseline;
        let sent = |usage: snout_core::Usage| {
            usage
                .input_tokens
                .saturating_add(usage.cache_read_tokens)
                .saturating_add(usage.cache_creation_tokens)
        };
        (
            sent(now).saturating_sub(sent(before)),
            now.output_tokens.saturating_sub(before.output_tokens),
        )
    }

    fn summarize_turn(&mut self) {
        if let Some(started) = self.turn_started_at.take() {
            let elapsed = status::fmt_elapsed_compact(started.elapsed().as_secs());
            let tokens = self
                .session_usage()
                .total()
                .saturating_sub(self.turn_usage_baseline.total());
            let tokens = (tokens > 0).then(|| view::compact_count(tokens));
            self.transcript.summarize_turn(&elapsed, tokens.as_deref());
        }
    }

    fn receive(&mut self, frame: &Value) {
        if let Panel::Usage(panel) = &mut self.panel
            && panel.analytics.request_id().is_some()
            && frame["id"].as_u64() == panel.analytics.request_id()
        {
            panel.analytics.receive(frame);
            return;
        }
        if let Some(request) = frame["id"].as_u64()
            && frame.get("method").is_none()
        {
            if let Some(index) = self
                .plans
                .draft_actions
                .iter()
                .position(|id| *id == request)
            {
                self.plans.draft_actions.remove(index);
                if let Some(error) = frame["error"]["message"].as_str() {
                    self.show_notice(Notice::error(error));
                }
                return;
            }
            if let Some(index) = self
                .plans
                .delete_requests
                .iter()
                .position(|(id, _)| *id == request)
            {
                let (_, slug) = self.plans.delete_requests.remove(index);
                self.plan_deleted(&slug, frame);
                return;
            }
            if let Some(index) = self
                .plans
                .run_requests
                .iter()
                .position(|(id, _)| *id == request)
            {
                let (_, slug) = self.plans.run_requests.remove(index);
                self.plans.add_answered(request, !frame["error"].is_null());
                if frame["error"]["code"] == snout_agent::plan::PLAN_UNTRUSTED_ERROR {
                    self.plans.refused_from_elsewhere(&slug);
                    self.flash("This plan came from elsewhere · read it, then hold s to start it");
                } else if let Some(error) = frame["error"]["message"].as_str() {
                    self.show_notice(Notice::error(error));
                } else {
                    self.goal_handed_to_plan(&slug, &frame["result"]);
                }
                return;
            }
            if self.plans.trust_answered(frame) {
                return;
            }
        }
        if frame["method"] == PLAN_RUN_STATUS_EVENT {
            self.plan_run_status(&frame["params"]);
            return;
        }
        if frame["method"] == snout_agent::ship::SHIP_STATUS_EVENT {
            self.ship_status(&frame["params"]);
            return;
        }
        if self.ship_answered(frame) {
            return;
        }
        if frame["method"] == SESSION_GOAL_EVENT {
            self.goal_checked(&frame["params"]);
            return;
        }
        if self
            .plans
            .agent_answered(frame, &self.options.workspace, self.theme)
        {
            return;
        }
        if self.goal_answered(frame) || self.planning_answered(frame) {
            return;
        }
        if frame["method"] == PLAN_DRAFT_STATUS_EVENT {
            self.plan_draft_status(&frame["params"]);
            return;
        }
        if frame["method"] == PLAN_STARTED_EVENT {
            self.started_on_its_own(&frame["params"]);
            return;
        }
        if self.welcome_request.is_some() && frame["id"].as_u64() == self.welcome_request {
            self.welcome_request = None;
            self.welcome_sessions.update(&frame["result"]);
            return;
        }
        if let Some(client) = self.client.as_mut() {
            client.update_usage(frame);
            client.update_title(frame);
        }
        if frame["method"] == STEER_NOTIFICATION {
            self.confirm_steer(&frame["params"]);
            return;
        }
        if self.receive_steer_response(frame) {
            return;
        }
        if frame["method"] == "session/request_permission" {
            if let Some(permission) = Permission::from_frame(frame, &self.options.workspace)
                && !self
                    .permissions
                    .iter()
                    .any(|pending| pending.id == permission.id)
            {
                self.quit_deadline = None;
                self.transcript
                    .update(&json!({"sessionUpdate":"tool_call_update",
                    "toolCallId":permission.call,"title":permission.tool,"status":"pending"}));
                self.transcript_pointer.reset();
                self.menu_pointer.reset();
                self.permissions.push_back(permission);
                self.attention();
            }
        } else if frame["method"] == "session/update" {
            let update = &frame["params"]["update"];
            if update["configOptions"].is_array() {
                self.menu_pointer.reset();
                if let Panel::Models(picker) = &mut self.panel {
                    picker.pointer.reset();
                }
            }
            self.apply_configuration(update);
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
            // A call may have changed the recipes the side pane shows.
            if update["status"] == "completed" {
                self.plans.refresh_recipes(&self.options.workspace);
            }
            let ship = &update["_meta"][snout_agent::ship::SHIP_REPORT_META];
            if ship["action"] == "push" {
                self.plans.ships.pushed = ship["branch"].as_str().map(str::to_owned);
            }
            // The goal went to a plan: the session plans it from here.
            if update["_meta"][snout_core::stream::GOAL_PLAN_META].is_object()
                && let Some(client) = self.client.as_mut()
            {
                client.planning = true;
            }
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
            let stop_reason = frame["result"]["stopReason"].as_str();
            let previous_model = self.client.as_ref().map(|client| client.model.clone());
            if kind == RequestKind::Prompt {
                self.attention();
                self.summary.clear();
                self.transcript.end_turn(stop_reason == Some("cancelled"));
                self.permissions.clear();
                self.followups.finish_turn(stop_reason == Some("end_turn"));
                self.finish_prompt(frame);
            }
            self.apply_configuration(&frame["result"]);
            if kind == RequestKind::Compact
                && let Some(client) = self.client.as_mut()
                && let Ok(usage) = serde_json::from_value(frame["result"]["usage"].clone())
            {
                client.usage = Some(usage);
            }
            if let Some(notice) = Notice::from_rpc(
                &frame["error"],
                &self.options.accounts[self.active].name,
                self.client
                    .as_ref()
                    .map_or("", |client| client.model.as_str()),
            ) {
                self.show_notice(notice);
            } else if kind == RequestKind::Prompt
                && let Some(reason) = stop_reason
            {
                self.notice = None;
                if let Some(notice) = Notice::from_stop_reason(reason, self.transcript.has_reply())
                {
                    self.show_notice(notice);
                }
            }
            self.status.clear();
            if stop_reason == Some("cancelled") {
                self.flash = Some(Flash::new("Turn cancelled"));
            } else if kind == RequestKind::Compact && frame["result"]["compacted"].is_boolean() {
                self.flash = Some(Flash::new(if frame["result"]["compacted"] == true {
                    "Older context compacted"
                } else {
                    "No context to compact for this session"
                }));
            }
            if kind == RequestKind::Prompt {
                self.summarize_turn();
                if stop_reason.is_some_and(|reason| reason != "cancelled") {
                    self.record_model(ModelActivity::CompletedTurn);
                }
            } else if frame["result"]["configOptions"].is_array()
                && (kind == RequestKind::ModelSelection
                    || self.client.as_ref().map(|client| &client.model) != previous_model.as_ref())
            {
                self.record_model(ModelActivity::Selected);
            }
            if kind == RequestKind::SessionList
                && let Panel::Sessions(picker) = &mut self.panel
            {
                self.menu_pointer.reset();
                picker.update(&frame["result"]);
            }
            if kind == RequestKind::SavedSessionEdit
                && let Some(target) = frame["result"]["sessionId"].as_str()
            {
                let title = frame["result"]["title"].as_str();
                self.welcome_sessions.apply_edit(target, title);
                if let Panel::Sessions(picker) = &mut self.panel {
                    picker.apply_edit(target, title);
                }
                if let Some(client) = &mut self.client
                    && client.session == target
                    && let Some(title) = title
                {
                    client.title = Some(title.to_owned());
                }
                self.flash(if title.is_some() {
                    "Session renamed"
                } else {
                    "Session deleted from history"
                });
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
                self.panel = Panel::Catalog(Catalog {
                    kind,
                    items,
                    picker: Picker::default(),
                });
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
            self.show_notice(Notice::warning(&error.to_string()));
        }
    }

    fn record_model(&mut self, activity: ModelActivity) {
        let Some(model) = self
            .client
            .as_ref()
            .map(|client| client.model.as_str())
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        self.models.history.record(model, activity);
        if let Some(observe) = self.models.observe {
            match observe(model, activity) {
                Ok(Some(history)) => self.models.history = history,
                Ok(None) => {}
                Err(_) => self.flash("Could not remember model history"),
            }
        }
    }

    async fn cycle_permissions(&mut self) -> Result<()> {
        let Some(client) = self.client.as_mut() else {
            self.flash("Open a session to select a permission mode");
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

    async fn interrupt_turn(&mut self) -> Result<()> {
        if self.is_turn()
            && let Some(client) = self.client.as_mut()
        {
            client.cancel().await?;
            if !self.followups.queued.is_empty() || !self.followups.steering.is_empty() {
                self.followups.paused = true;
            }
            self.status = "Cancelling…".to_owned();
        }
        Ok(())
    }

    fn slash_open(&self) -> bool {
        !self.slash_hidden && slash_query(self.composer.text())
    }

    fn command_menu(&self) -> command_list::CommandMenu {
        command_list::menu(self.composer.text(), &self.command_uses)
    }

    /// Ctrl+P: the command list in the composer, keeping any draft aside.
    fn open_command_list(&mut self) {
        if !slash_query(self.composer.text()) {
            let draft = self.composer.text().to_owned();
            if !draft.is_empty() {
                self.stashed_draft = Some(draft);
            }
            self.composer.replace("/");
        }
        self.slash_hidden = false;
        self.slash_selected = 0;
    }

    fn restore_draft(&mut self) {
        if let Some(draft) = self.stashed_draft.take() {
            self.composer.replace(&draft);
            self.slash_hidden = true;
        }
    }

    /// Run a command typed or picked in the composer, and count it so the
    /// list can lead with the ones used most.
    async fn run_typed_command(&mut self, command: BuiltIn, args: &str) -> Result<bool> {
        CommandUse::record(&mut self.command_uses, command.name(), BuiltIn::ALL.len());
        if let Some(record) = self.record_command
            && let Err(error) = record(command.name())
        {
            self.show_notice(Notice::warning(&format!(
                "Could not save command history: {error}"
            )));
        }
        let quit = self.run_command(command, args).await?;
        self.restore_draft();
        Ok(quit)
    }

    async fn compose_key(&mut self, key: KeyEvent) -> Result<bool> {
        self.composer.tick();
        // With the tray focused, its keys act on the chosen attachment.
        if self.tray_focus.is_some() && key.kind == KeyEventKind::Press {
            match self.tray_key(key) {
                TrayAction::Leave => return Ok(false),
                TrayAction::Remove(name) => {
                    self.flash(format!(
                        "Removed {name} and its mark in the draft   ^Z put back"
                    ));
                    return Ok(false);
                }
                TrayAction::Restore(name) => {
                    self.flash(format!("Put back {name}   ^Z put back"));
                    return Ok(false);
                }
                TrayAction::Preview(index) => {
                    self.preview_attachment(index);
                    return Ok(false);
                }
                TrayAction::None => {}
            }
        }
        // ^Z after a removal puts the attachment back; the composer's own undo
        // puts its mark back where it was.
        if self
            .tray
            .removed
            .as_ref()
            .is_some_and(|removed| removed.undo_depth == self.composer.undo_depth())
            && Action::Undo.matches(key)
            && key.kind == KeyEventKind::Press
            && !self.slash_open()
            && let Some(name) = self.restore_attachment(false)
        {
            self.flash(format!("Put back {name}"));
            // The composer's own undo, below, puts the mark back where it was.
        }
        // ↑ from the draft's first line walks into the tray.
        if key.kind == KeyEventKind::Press
            && key.code == KeyCode::Up
            && key.modifiers.is_empty()
            && !self.slash_open()
            && self.mentions.query.is_none()
            && self.tray_up_from_draft()
        {
            return Ok(false);
        }
        if self.slash_open() && key.modifiers.is_empty() {
            let commands = self.command_menu().commands().to_vec();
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
                            if self.is_turn() && BuiltIn::parse(self.composer.text()).is_some() {
                                self.enqueue_draft();
                                return Ok(false);
                            }
                            let text = if command == BuiltIn::Resume {
                                "/resume "
                            } else {
                                command.name()
                            };
                            self.composer.replace(text);
                            self.slash_hidden = true;
                            return Ok(false);
                        }
                        if self.command_waits(command, "") {
                            return Ok(false);
                        }
                        self.composer.replace("");
                        return self.run_typed_command(command, "").await;
                    }
                    self.flash("No matching command");
                    return Ok(false);
                }
                KeyCode::Esc => {
                    self.slash_hidden = true;
                    self.restore_draft();
                    return Ok(false);
                }
                _ => {}
            }
        }
        if Action::Queue.matches(key) && key.kind == KeyEventKind::Press && self.is_turn() {
            self.composer.key(key, false);
            self.enqueue_draft();
            return Ok(false);
        }
        if Action::Queue.matches(key)
            && key.kind == KeyEventKind::Press
            && !self.tray.items.is_empty()
            && self.request.is_none()
        {
            self.panel = Panel::Attach(attachments::AttachmentPanel::default());
            return Ok(false);
        }
        self.slash_selected = 0;
        if self.request.is_some()
            && Action::Send.matches(key)
            && key.kind == KeyEventKind::Press
            && let Some((command, args)) = BuiltIn::parse(self.composer.text())
        {
            let args = args.to_owned();
            if self.command_waits(command, &args) {
                return Ok(false);
            }
            self.composer.replace("");
            return self.run_typed_command(command, &args).await;
        }
        // Leaving the menu with Esc keeps the typed draft. Editing it reopens the matches.
        if matches!(
            key.code,
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
        ) {
            self.slash_hidden = false;
        }
        let allow_submit = self.request.is_none() || self.is_turn();
        if let Some(prompt) = self.composer.key(key, allow_submit) {
            if self.is_turn() {
                self.steer_turn(prompt).await;
                return Ok(false);
            }
            return self.submit(prompt).await;
        }
        if key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && key.kind == KeyEventKind::Press
            && self.request.is_none()
            && self.composer.text().is_empty()
            && self.has_attachments()
        {
            return self.submit(String::new()).await;
        }
        Ok(false)
    }

    /// Switch to an account that already has what it needs to connect.
    async fn select_account(&mut self, account: usize) -> Result<()> {
        if self.client.is_none() || account != self.active {
            let thread = self
                .options
                .thread
                .clone()
                .filter(|_| self.active == account);
            if !self.open(account, thread.as_deref(), None).await {
                return Ok(());
            }
        } else {
            self.panel = Panel::Compose;
        }
        self.remember_config();
        self.remember_account(account);
        Ok(())
    }

    /// Start with `account` the next time Snout starts.
    fn remember_account(&mut self, account: usize) {
        if let Some(store) = self.account_store
            && let Err(error) = store.select(account)
        {
            self.show_notice(Notice::warning(&error.to_string()));
        }
    }

    async fn submit(&mut self, prompt: String) -> Result<bool> {
        if let Some((command, args)) = BuiltIn::parse(&prompt) {
            let args = args.to_owned();
            return self.run_typed_command(command, &args).await;
        }
        if self.client.is_some() {
            let draft = PromptDraft {
                text: prompt,
                tray: std::mem::take(&mut self.tray),
            };
            if let Err((draft, error)) = self.send_prompt(draft, PromptSource::Composer).await {
                self.composer.replace(&draft.text);
                self.tray = draft.tray;
                self.report_send_error(error);
            }
        } else {
            self.composer.replace(&prompt);
            self.flash("Select an account to start a session");
            self.open_accounts();
        }
        Ok(false)
    }

    /// A blocked send keeps the draft and says why in the footer, beside the
    /// tray's red chips; any other failure is a notice.
    fn report_send_error(&mut self, error: anyhow::Error) {
        if error.is::<BlockedSend>() {
            self.notice = None;
            return;
        }
        self.show_notice(Notice::error(&error.to_string()));
    }

    async fn send_prompt(
        &mut self,
        draft: PromptDraft,
        source: PromptSource,
    ) -> std::result::Result<(), (PromptDraft, anyhow::Error)> {
        // Nothing leaves half-attached: every attachment is checked first.
        let blocked = attachments::blocked(&draft.tray, self.accepts_images());
        if let Some(number) = attachments::dangling_mark(&draft.tray.items, &draft.text) {
            return Err((
                draft,
                anyhow::anyhow!("[image {number}] names no image in the tray · ↑ attachments"),
            ));
        }
        if !blocked.is_empty() {
            let message = nothing_sent_message(blocked.len());
            self.refused_send = Some(blocked);
            return Err((draft, anyhow::Error::new(BlockedSend(message))));
        }
        let sent = async {
            let client = self
                .client
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Open a session to send a prompt"))?;
            let parts = attachments::prompt_parts(&draft.text, &draft.tray)?;
            let label = attachments::prompt_label(&parts);
            Ok((client.prompt(&parts, &draft.tray).await?, label))
        }
        .await;
        let (id, label) = match sent {
            Ok(sent) => sent,
            Err(error) => return Err((draft, error)),
        };
        self.request = Some((id, RequestKind::Prompt));
        self.turn_started_at = Some(Instant::now());
        self.turn_usage_baseline = self.session_usage();
        self.status.clear();
        self.notice = None;
        self.remember_prompt(&draft.text);
        self.transcript
            .submit_with(&label, &attachment_names(&draft));
        self.transcript.begin_turn();
        if let Some(client) = self.client.as_mut()
            && client.title.is_none()
        {
            client.title = session_title_preview(&safe_text(&draft.text));
        }
        self.sent_prompt = Some(SentPrompt { draft, source });
        self.retry_prompt = None;
        self.tray.removed = None;
        if source == PromptSource::Composer {
            self.scroll.latest();
        }
        self.summary.clear();
        Ok(())
    }

    fn finish_prompt(&mut self, frame: &Value) {
        let Some(SentPrompt {
            draft: prompt,
            source,
        }) = self.sent_prompt.take()
        else {
            return;
        };
        if source == PromptSource::Queue && frame.get("error").is_some() {
            if frame["error"]["code"] == -32602 {
                self.transcript.remove_unsent();
            }
            self.followups.queued.push_front(prompt);
            self.followups.paused = true;
        } else if frame["error"]["data"]["retryable"] == true {
            self.retry_prompt = Some(prompt);
        } else if !prompt.tray.items.is_empty() && frame["error"]["code"] == -32602 {
            self.transcript.remove_unsent();
            if self.composer.text().is_empty() && !self.has_attachments() {
                self.composer.replace(&prompt.text);
                self.tray = prompt.tray;
            } else {
                self.retry_prompt = Some(prompt);
            }
        }
    }

    /// `/attach <path>` and a path added from the panel: an image joins the
    /// tray with a mark at the caret; any other workspace file goes after the text.
    fn add_attachment(&mut self, path: &str) -> bool {
        // A file dropped into the panel arrives quoted or as an address, and
        // several files can arrive at once; anything else is one path.
        let paths = attachments::dropped_paths(path, &self.options.workspace)
            .and_then(|paths| {
                paths
                    .iter()
                    .map(|path| path.to_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .unwrap_or_else(|| vec![path.to_owned()]);
        let pending = (|| -> Result<()> {
            for path in &paths {
                match Image::new(&self.options.workspace, path) {
                    Ok(image) => self
                        .attach_image_at_caret(image)
                        .map(|_| ())
                        .ok_or_else(|| anyhow::anyhow!("That image is already in the tray"))?,
                    // An image path says what is wrong with the image, not
                    // that it is no workspace file.
                    Err(error) if attachments::image_mime(std::path::Path::new(path)).is_some() => {
                        return Err(error);
                    }
                    Err(_) => self
                        .attach_file(FileMention::new(&self.options.workspace, path)?)
                        .then_some(())
                        .ok_or_else(|| anyhow::anyhow!("That file is already in the tray"))?,
                }
            }
            Ok(())
        })();
        self.notice = None;
        if let Err(error) = &pending {
            self.show_notice(Notice::error(&error.to_string()));
        }
        pending.is_ok()
    }

    fn has_attachments(&self) -> bool {
        !self.tray.items.is_empty()
    }

    async fn run_command(&mut self, command: BuiltIn, args: &str) -> Result<bool> {
        if !args.is_empty() && !command.accepts_args() {
            self.show_notice(Notice::error(&format!(
                "{} takes no arguments",
                command.name()
            )));
            return Ok(false);
        }
        self.status.clear();
        match command {
            BuiltIn::Quit => return Ok(true),
            BuiltIn::Accounts => self.open_accounts(),
            BuiltIn::Machines => self.open_machines(),
            BuiltIn::Model => self.open_model_picker(),
            BuiltIn::Permissions => self.open_setting(Setting::Permissions),
            BuiltIn::Effort => self.open_setting(Setting::Effort),
            BuiltIn::Usage => {
                self.panel = Panel::Usage(usage_panel::UsagePanel::new(usage_panel::Tab::Usage))
            }
            BuiltIn::Status => self.panel = Panel::Status,
            BuiltIn::Theme if args.is_empty() => {
                let selected = Theme::ALL
                    .iter()
                    .position(|&theme| theme == self.theme)
                    .unwrap_or(0);
                self.panel = Panel::Theme(Themes::at(selected));
            }
            BuiltIn::Theme => {
                if let Some(theme) = Theme::ALL
                    .into_iter()
                    .find(|theme| theme.name().eq_ignore_ascii_case(args))
                {
                    self.apply_theme(theme);
                } else {
                    self.show_notice(Notice::error(
                        "Unknown theme. Open /theme to see available themes.",
                    ));
                }
            }
            BuiltIn::Compact => {
                if let Some(client) = self.client.as_mut() {
                    let id = client
                        .request(SESSION_COMPACT_REQUEST, json!({"sessionId":client.session}))
                        .await?;
                    self.request = Some((id, RequestKind::Compact));
                    self.status = "Compacting context…".to_owned();
                } else {
                    self.flash("Open a session first");
                }
            }
            BuiltIn::Statusline => self.configure_status_line(args),
            BuiltIn::Copy => self.open_copy_menu(),
            BuiltIn::Pwd => self.flash(self.options.workspace.display().to_string()),
            BuiltIn::Export | BuiltIn::Rename | BuiltIn::Fork => {
                self.session_command(command, args).await;
            }
            BuiltIn::Queue => self.panel = Panel::Queue(Queue::default()),
            BuiltIn::Skills => self.open_catalog(CatalogKind::Skills).await?,
            BuiltIn::Mcp => self.open_catalog(CatalogKind::Mcp).await?,
            BuiltIn::Attach if args.is_empty() => {
                self.panel = Panel::Attach(attachments::AttachmentPanel::default())
            }
            BuiltIn::Attach => {
                self.add_attachment(args);
            }
            BuiltIn::Mention => self.mention_file(args),
            BuiltIn::Help => self.panel = Panel::Help(PagerView::new(false)),
            BuiltIn::Diff => {
                self.panel = Panel::Pager {
                    view: PagerView::new(false),
                    diffs_only: true,
                }
            }
            BuiltIn::New | BuiltIn::Clear => {
                if self.open(self.active, None, None).await && command == BuiltIn::Clear {
                    self.composer.replace("");
                    self.tray = Tray::default();
                    self.tray_focus = None;
                    self.slash_selected = 0;
                    self.slash_hidden = false;
                    self.clear_screen = true;
                }
                if !args.is_empty() && self.notice.is_none() {
                    self.session_command(BuiltIn::Rename, args).await;
                }
            }
            BuiltIn::Plan if args.is_empty() => {
                self.plans.open_list(&self.options.workspace);
            }
            BuiltIn::Goal => self.goal_command(args).await?,
            BuiltIn::Recipes => self.show_recipes(),
            BuiltIn::Test => self.test_command(args).await?,
            BuiltIn::Ship => self.ship_command(args).await,
            BuiltIn::Plan if args.eq_ignore_ascii_case("off") => self.leave_planning().await?,
            BuiltIn::Plan => self.plan_words(args).await?,
            BuiltIn::Start => self.start_planned().await?,
            BuiltIn::Resume if args.is_empty() => {
                if let Some(client) = self.client.as_mut() {
                    let id = client.list_sessions(&self.options.workspace, None).await?;
                    self.request = Some((id, RequestKind::SessionList));
                    self.status.clear();
                    self.panel = Panel::Sessions(Sessions::default());
                } else {
                    self.panel = Panel::Resume(text_panel::TextPanel::default());
                }
            }
            BuiltIn::Resume => {
                self.open(self.active, Some(args), None).await;
            }
        }
        Ok(false)
    }

    fn command_waits(&mut self, command: BuiltIn, args: &str) -> bool {
        let Some((_, kind)) = self.request else {
            return false;
        };
        // `/plan` alone opens the list at any time; `/plan <words>` adds a
        // message to the conversation, so it waits like a prompt would.
        let drafts = command == BuiltIn::Plan && !args.trim().is_empty();
        if command.runs_while_waiting() && !drafts {
            return false;
        }
        let pending = if kind == RequestKind::Prompt {
            "the current turn"
        } else {
            "the current request"
        };
        self.flash(format!(
            "{} is available when {pending} finishes",
            command.name()
        ));
        true
    }

    async fn open_catalog(&mut self, kind: CatalogKind) -> Result<()> {
        if let Some(client) = self.client.as_mut() {
            let id = client.catalog(kind.key()).await?;
            self.request = Some((id, RequestKind::Catalog(kind)));
        } else {
            self.flash("Open a session from /accounts to browse its catalog");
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
        self.panel = Panel::Settings(Settings {
            setting,
            picker: Picker::at(selected.unwrap_or(0)),
        });
    }

    fn open_model_picker(&mut self) {
        let (choices, current) = self.client.as_ref().map_or_else(
            || (Vec::new(), ""),
            |client| {
                (
                    ModelChoice::from_options(client.choices("model")),
                    client.model.as_str(),
                )
            },
        );
        self.panel = Panel::Models(ModelPicker::new(&choices, &self.models.history, current));
    }

    async fn activate_model_row(&mut self, index: usize) -> Result<()> {
        let (Panel::Models(picker), Some(client)) = (&mut self.panel, self.client.as_mut()) else {
            return Ok(());
        };
        let choices = ModelChoice::from_options(client.choices("model"));
        let rows = picker.rows(&choices, &self.models.history, &client.model);
        match rows.get(index) {
            Some(ModelRow::ShowOlder) => {
                picker.older = true;
                picker.picker.selected = 0;
                picker.pointer.reset();
            }
            Some(ModelRow::Back) => self.open_model_picker(),
            Some(ModelRow::Choice(choice)) if self.request.is_none() => {
                let id = client.configure("model", json!(choice.id)).await?;
                self.request = Some((id, RequestKind::ModelSelection));
                self.panel = Panel::Compose;
            }
            _ => {}
        }
        Ok(())
    }

    fn account_for_model(&self, model: &str) -> Option<usize> {
        let (provider, _) = model.split_once('/')?;
        let serves = |account: &Account| {
            account.models.iter().any(|model| {
                model
                    .split_once('/')
                    .is_some_and(|(prefix, _)| prefix == provider)
            })
        };
        // A provider with several endpoints keeps the one in use.
        if serves(&self.options.accounts[self.active]) {
            return Some(self.active);
        }
        self.options.accounts.iter().position(|account| {
            account.models.iter().any(|model| {
                model
                    .split_once('/')
                    .is_some_and(|(prefix, _)| prefix == provider)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_quit_confirmation_arms_a_new_window() {
        let now = Instant::now();
        let mut deadline = None;
        assert!(!confirm_quit(&mut deadline, now));
        assert!(!confirm_quit(&mut deadline, now + QUIT_CONFIRMATION));
        assert!(confirm_quit(
            &mut deadline,
            now + QUIT_CONFIRMATION + Duration::from_millis(200)
        ));
    }

    pub(super) fn test_app() -> App<'static> {
        test_app_with(vec![Account {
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
        }])
    }

    pub(super) fn test_app_with(accounts: Vec<Account>) -> App<'static> {
        App::new(
            Options {
                workspace: PathBuf::new(),
                thread: None,
                accounts,
                initial_account: 0,
                key_file: None,
                check_key: None,
                providers: Vec::new(),
                local_machine: LocalMachine::default(),
                machines: Vec::new(),
                ssh_hosts: Vec::new(),
                check_machine: None,
                machines_problem: None,
                refresh_local_machine: None,
            },
            &|_, _| unreachable!(),
            &|_| Ok(()),
            None,
            ModelPreferences::default(),
        )
    }

    #[test]
    fn the_tab_title_leads_with_a_turning_glyph_during_a_turn() {
        let mut app = test_app();
        assert_eq!(app.terminal_title(), "Snout");
        app.request = Some((17, RequestKind::Prompt));
        app.turn_started_at = Some(Instant::now());
        assert_eq!(app.terminal_title(), "◐ Snout");
        app.turn_started_at = Instant::now().checked_sub(status::TITLE_FRAME * 2);
        assert_eq!(app.terminal_title(), "◑ Snout");
        app.request = None;
        assert_eq!(app.terminal_title(), "Snout");
    }

    #[tokio::test]
    async fn only_a_second_ctrl_c_press_confirms_quit() {
        let mut app = test_app();
        app.composer.replace("Keep this draft");
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let repeat = KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        );
        assert!(!app.key(ctrl_c).await.unwrap());
        assert!(!app.key(repeat).await.unwrap());
        assert_eq!(app.composer.text(), "Keep this draft");

        app.event(Event::FocusLost).await.unwrap();
        assert!(app.quit_deadline.is_none());
        assert!(!app.key(ctrl_c).await.unwrap());
        assert!(app.key(ctrl_c).await.unwrap());
    }

    #[tokio::test]
    async fn slash_menu_shows_during_a_turn_and_dispatches_local_commands() {
        let mut app = test_app();
        app.request = Some((17, RequestKind::Prompt));
        app.composer.replace("/mo");
        assert!(app.slash_open());
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.key(enter).await.unwrap());
        assert_eq!(app.composer.text(), "/mo");
        assert!(
            app.flash
                .as_ref()
                .unwrap()
                .text
                .starts_with("/model is available")
        );
        assert!(matches!(app.request, Some((17, RequestKind::Prompt))));

        app.composer.replace("/clear");
        app.key(enter).await.unwrap();
        assert_eq!(app.composer.text(), "/clear");
        assert!(
            app.flash
                .as_ref()
                .unwrap()
                .text
                .starts_with("/clear is available")
        );
        assert!(!app.clear_screen);

        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .await
            .unwrap();
        assert!(!app.slash_open());
        app.composer.replace("/usage");
        app.key(enter).await.unwrap();
        assert!(matches!(app.panel, Panel::Usage(_)));
        assert!(matches!(app.request, Some((17, RequestKind::Prompt))));
    }

    #[tokio::test]
    async fn confirmed_steers_are_consumed_and_unread_steers_pause_in_their_own_queue() {
        use self::followups::PendingSteer;

        let mut app = test_app();
        app.switch_follow_ups("original");
        app.request = Some((7, RequestKind::Prompt));
        for (request, text) in [(8, "delivered"), (9, "unread")] {
            app.followups.steering.push(PendingSteer {
                request,
                id: None,
                text: text.to_owned(),
            });
            app.receive(&json!({"id":request,"result":{"steerId":request - 7}}));
        }
        let confirmation = json!({"method":STEER_NOTIFICATION,"params":{
            "sessionId":"original","steerId":1,"text":"delivered"
        }});
        app.receive(&confirmation);
        app.receive(&confirmation);
        assert_eq!(app.followups.steering.len(), 1);

        app.composer.replace("queued follow-up");
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        app.key(tab).await.unwrap();
        assert!(app.composer.text().is_empty());
        app.receive(&json!({"id":7,"result":{"stopReason":"cancelled"}}));
        assert!(app.followups.paused);
        assert!(app.followups.steering.is_empty());
        let drafts: Vec<_> = app
            .followups
            .queued
            .iter()
            .map(|entry| entry.text.as_str())
            .collect();
        assert_eq!(drafts, ["unread", "queued follow-up"]);
        app.switch_follow_ups("other");
        assert!(app.followups.queued.is_empty());
        app.switch_follow_ups("original");
        assert_eq!(app.followups.queued.len(), 2);
        assert!(app.followups.paused);
    }
}
