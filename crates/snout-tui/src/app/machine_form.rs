//! Adding and editing machines in `/machines` (Board 15, Step B):
//! Host (completing from `~/.ssh/config`), Folder, Use, When, and the
//! read-only SSH check that runs before saving.

use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::{App, Panel};
use crate::machines::{
    DEFAULT_MACHINE_FOLDER, LOCAL_MACHINE_NAME, MachineCheckReport, MachineCheckResult,
    MachineDraft, MachineUse, MachineWhen, check_when_rule, complete_ssh_host, derive_machine_name,
    format_elapsed,
};
use crate::surface;
use crate::text::safe_text;
use crate::ui::{keys::Keys, pane::Pane, section::pad_between, table::cell};

/// Width of the left field label column (`Host`, `Folder`, `Use`, `When`).
const LABEL_WIDTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Host,
    Folder,
    Use,
    When,
}

impl Field {
    const ALL: [Self; 4] = [Self::Host, Self::Folder, Self::Use, Self::When];

    fn next(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    fn prev(self) -> Self {
        let index = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

pub(super) struct MachineForm {
    /// Index of the saved machine being edited, or `None` when adding.
    pub editing: Option<usize>,
    /// Name and host when editing. The name stays while the host does.
    pub original_name: Option<String>,
    pub original_host: Option<String>,
    pub host: String,
    pub folder: String,
    pub use_for: MachineUse,
    pub when: MachineWhen,
    pub field: Field,
    /// Prefix and cycle counter for `~/.ssh/config` tab completion on `Host`.
    pub completion_prefix: Option<String>,
    pub completion_index: usize,
    /// Latest SSH check result for the current `(host, folder)`.
    pub check: Option<MachineCheckResult>,
    /// True whenever `host` or `folder` changed since the last successful check.
    pub dirty_target: bool,
    /// Validation or save error.
    pub problem: Option<String>,
    /// The number of the check running for what the form holds now.
    pub checking: Option<u64>,
    /// Save as soon as the running check passes: Enter on an edit whose host
    /// or folder changed.
    pub save_when_checked: bool,
}

impl MachineForm {
    pub fn new_add() -> Self {
        Self {
            editing: None,
            original_name: None,
            original_host: None,
            host: String::new(),
            folder: DEFAULT_MACHINE_FOLDER.to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Idle,
            field: Field::Host,
            completion_prefix: None,
            completion_index: 0,
            check: None,
            dirty_target: true,
            problem: None,
            checking: None,
            save_when_checked: false,
        }
    }

    pub fn new_edit(index: usize, machine: &crate::machines::Machine) -> Self {
        let check = if machine.unknown_host_key {
            Some(MachineCheckResult::UnknownHostKey {
                detail: machine.check_error.clone().unwrap_or_default(),
                elapsed_ms: 0,
            })
        } else if let Some(detail) = &machine.parse_error {
            Some(MachineCheckResult::ParseError {
                detail: detail.clone(),
                elapsed_ms: 0,
            })
        } else if machine.offline {
            Some(MachineCheckResult::Offline {
                detail: machine.check_error.clone().unwrap_or_default(),
            })
        } else {
            machine.check.clone().map(MachineCheckResult::Ready)
        };
        Self {
            editing: Some(index),
            original_name: Some(machine.name.clone()),
            original_host: Some(machine.host.clone()),
            host: machine.host.clone(),
            folder: machine.folder.clone(),
            use_for: machine.use_for,
            when: machine.when,
            field: Field::Host,
            completion_prefix: None,
            completion_index: 0,
            check,
            dirty_target: false,
            problem: None,
            checking: None,
            save_when_checked: false,
        }
    }

    /// The machine's name: kept while editing the same host, and taken from
    /// the host otherwise, so a machine moved to another host doesn't keep a
    /// name that points somewhere else.
    pub fn effective_name(&self) -> String {
        if let (Some(name), Some(host)) = (&self.original_name, &self.original_host)
            && self.host.trim() == host.trim()
        {
            return name.clone();
        }
        derive_machine_name(&self.host)
    }

    pub fn draft(&self) -> MachineDraft {
        MachineDraft {
            name: self.effective_name(),
            host: self.host.trim().to_owned(),
            folder: self.folder.trim().to_owned(),
            use_for: self.use_for,
            when: self.when,
        }
    }

    pub fn ready_report(&self) -> Option<&MachineCheckReport> {
        match &self.check {
            Some(MachineCheckResult::Ready(report)) if report.known_host => Some(report),
            _ => None,
        }
    }

    fn mark_target_changed(&mut self) {
        self.dirty_target = true;
        self.check = None;
        self.checking = None;
        self.save_when_checked = false;
        self.problem = None;
        self.completion_prefix = None;
        self.completion_index = 0;
    }

    pub fn paste(&mut self, text: &str) {
        let cleaned = text.trim();
        match self.field {
            Field::Host => {
                for ch in cleaned
                    .chars()
                    .filter(|ch| !ch.is_whitespace() && !ch.is_control())
                {
                    self.host.push(ch);
                }
                self.mark_target_changed();
            }
            Field::Folder => {
                for ch in cleaned.chars().filter(|ch| !ch.is_control()) {
                    self.folder.push(ch);
                }
                self.mark_target_changed();
            }
            Field::Use | Field::When => {}
        }
    }

    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) {
        let width = frame.area().width.saturating_sub(4);
        let mut lines = vec![
            self.render_host_row(width),
            self.render_folder_row(width),
            self.render_use_row(),
            self.render_when_row(),
            Line::default(),
        ];

        // Check section (Board Step B rows 9-12)
        self.render_check_section(&mut lines, app, width);

        // Validation / save problem
        if let Some(problem) = &self.problem {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("× ", surface::fault()),
                Span::styled(
                    surface::fit(&safe_text(problem), usize::from(width).saturating_sub(4)),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
            ]));
        }

        let title = match &self.original_name {
            Some(name) if self.editing.is_some() => format!("Edit {}", safe_text(name)),
            _ => "Add a machine".to_owned(),
        };
        // `t` types into Host and Folder, so there the check is on ^T.
        let check_key = if matches!(self.field, Field::Host | Field::Folder) {
            "^T"
        } else {
            "t"
        };
        let keys = Keys::new(&[
            ("⏎", "save"),
            ("↑↓", "field"),
            ("←→", "choose"),
            (check_key, "check again"),
            ("esc", "cancel"),
        ]);
        let pane = Pane::new(title).meta_text("host · use · check").keys(keys);
        let area = pane.area(frame.area(), lines.len() as u16);
        let body = pane.render(frame, area);
        frame.render_widget(Paragraph::new(lines), body);
    }

    fn render_host_row(&self, width: u16) -> Line<'static> {
        let focused = self.field == Field::Host;
        let mut spans = field_prefix("Host", focused);
        let value = safe_text(&self.host);
        if value.is_empty() && focused {
            spans.push(Span::styled("▌", surface::accent_plain()));
        } else {
            spans.push(Span::styled(value, surface::foreground()));
            if focused {
                spans.push(Span::styled("▌", surface::accent_plain()));
            }
        }
        let right = vec![
            Span::styled("from ~/.ssh/config  ", surface::quiet()),
            Span::styled("⇥", surface::foreground()),
            Span::styled(" complete ", surface::quiet()),
        ];
        if spans.iter().map(Span::width).sum::<usize>()
            + right.iter().map(Span::width).sum::<usize>()
            + 2
            <= usize::from(width)
        {
            pad_between(&mut spans, right, width);
        }
        Line::from(spans)
    }

    fn render_folder_row(&self, width: u16) -> Line<'static> {
        let focused = self.field == Field::Folder;
        let mut spans = field_prefix("Folder", focused);
        spans.push(Span::styled(safe_text(&self.folder), surface::foreground()));
        if focused {
            spans.push(Span::styled("▌", surface::accent_plain()));
        }
        let right = vec![Span::styled(
            "each plan gets its own copy here ",
            surface::quiet(),
        )];
        if spans.iter().map(Span::width).sum::<usize>()
            + right.iter().map(Span::width).sum::<usize>()
            + 2
            <= usize::from(width)
        {
            pad_between(&mut spans, right, width);
        }
        Line::from(spans)
    }

    fn render_use_row(&self) -> Line<'static> {
        let focused = self.field == Field::Use;
        let mut spans = field_prefix("Use", focused);
        for (index, option) in MachineUse::ALL.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("   "));
            }
            if *option == self.use_for {
                spans.push(Span::styled(
                    format!("● {}", option.label()),
                    surface::accent(),
                ));
            } else {
                spans.push(Span::styled(
                    format!("○ {}", option.label()),
                    surface::quiet(),
                ));
            }
        }
        Line::from(spans)
    }

    fn render_when_row(&self) -> Line<'static> {
        let focused = self.field == Field::When;
        let mut spans = field_prefix("When", focused);
        for (index, option) in MachineWhen::ALL.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw("   "));
            }
            if *option == self.when {
                spans.push(Span::styled(
                    format!("● {}", option.label()),
                    surface::accent(),
                ));
            } else {
                spans.push(Span::styled(
                    format!("○ {}", option.label()),
                    surface::quiet(),
                ));
            }
        }
        Line::from(spans)
    }

    fn render_check_section(&self, lines: &mut Vec<Line<'static>>, app: &App<'_>, width: u16) {
        let room = usize::from(width).saturating_sub(2);
        if self.checking.is_some() {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("CHECKING OVER SSH", surface::quiet()),
            ]));
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    surface::fit(
                        &format!(
                            "Asking {} read-only questions. Esc stops it.",
                            safe_text(self.host.trim())
                        ),
                        room,
                    ),
                    surface::quiet(),
                ),
            ]));
            return;
        }
        match &self.check {
            Some(MachineCheckResult::Ready(report)) => {
                let mut header = vec![
                    Span::raw("  "),
                    Span::styled(
                        format!("CHECKED OVER SSH · {}", report.elapsed_label()),
                        surface::quiet(),
                    ),
                ];
                let right = if report.known_host {
                    vec![
                        Span::styled("✓", surface::ok()),
                        Span::styled(" known host ", surface::quiet()),
                    ]
                } else {
                    vec![Span::styled("× unknown host key ", surface::fault())]
                };
                pad_between(&mut header, right, width);
                lines.push(Line::from(header));

                // Summary line: Ubuntu 24.04 · 16 cores · 62 GB · 410 GB free · load 0.4 of 16
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        surface::fit(&safe_text(&report.detail_summary()), room),
                        surface::foreground(),
                    ),
                ]));

                // Present tools line: ✓ git 2.49   ✓ cargo 1.95   ✓ node 22   ✓ pnpm 10   ✓ rsync
                let found_tools: Vec<String> = report
                    .tools
                    .iter()
                    .filter(|tool| tool.found && tool.name != "sh")
                    .map(|tool| safe_text(&tool.display_label()))
                    .collect();
                if !found_tools.is_empty() {
                    let mut spans = vec![Span::raw("  ")];
                    for (index, label) in found_tools.iter().enumerate() {
                        if index > 0 {
                            spans.push(Span::raw("   "));
                        }
                        spans.push(Span::styled("✓ ", surface::ok()));
                        spans.push(Span::styled(label.clone(), surface::foreground()));
                    }
                    lines.push(Line::from(spans));
                }

                // Missing items line: × ast-grep   × reaches github.com   × sudo
                let mut missing: Vec<String> = report
                    .tools
                    .iter()
                    .filter(|tool| !tool.found)
                    .map(|tool| safe_text(&tool.name))
                    .collect();
                for remote in &report.remotes {
                    if !remote.reachable {
                        missing.push(format!("reaches {}", safe_text(&remote.target)));
                    }
                }
                if !report.has_sudo {
                    missing.push("sudo".to_owned());
                }
                if !missing.is_empty() {
                    let mut spans = vec![Span::raw("  ")];
                    for (index, item) in missing.iter().enumerate() {
                        if index > 0 {
                            spans.push(Span::raw("   "));
                        }
                        spans.push(Span::styled("× ", surface::fault()));
                        spans.push(Span::styled(item.clone(), surface::quiet()));
                    }
                    lines.push(Line::from(spans));
                }

                // If the chosen `When` rule currently fails, show why right away.
                if let Some(issue) =
                    check_when_rule(self.when, report, app.options.local_machine.power)
                {
                    let name = self.effective_name();
                    let label = if name.is_empty() {
                        "this machine"
                    } else {
                        &name
                    };
                    lines.push(Line::default());
                    lines.extend(super::machine_panels::render_rule_failure_card(
                        None,
                        &issue.card_lines(label),
                        None,
                        width,
                    ));
                }
            }
            Some(MachineCheckResult::UnknownHostKey { detail, elapsed_ms }) => {
                let mut header = vec![
                    Span::raw("  "),
                    Span::styled(
                        format!("CHECKED OVER SSH · {}", format_elapsed(*elapsed_ms)),
                        surface::quiet(),
                    ),
                ];
                pad_between(
                    &mut header,
                    vec![Span::styled(
                        "× host key not in known_hosts ",
                        surface::fault(),
                    )],
                    width,
                );
                lines.push(Line::from(header));
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled("× ", surface::fault()),
                    Span::styled(
                        surface::fit(
                            "Host key is not in ~/.ssh/known_hosts. Snout never accepts a new host key for you.",
                            room.saturating_sub(2),
                        ),
                        surface::foreground(),
                    ),
                ]));
                let hint = if detail.trim().is_empty() {
                    format!(
                        "Connect once with `ssh {}` to verify its key, then press ^T.",
                        safe_text(self.host.trim())
                    )
                } else {
                    safe_text(detail)
                };
                lines.push(Line::from(vec![
                    Span::raw("    "),
                    Span::styled(
                        surface::fit(&hint, room.saturating_sub(2)),
                        surface::quiet(),
                    ),
                ]));
            }
            Some(MachineCheckResult::Offline { detail }) => {
                let mut header = vec![
                    Span::raw("  "),
                    Span::styled("CHECKED OVER SSH", surface::quiet()),
                ];
                pad_between(
                    &mut header,
                    vec![Span::styled("× no answer ", surface::fault())],
                    width,
                );
                lines.push(Line::from(header));
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled("× ", surface::fault()),
                    Span::styled(
                        surface::fit(
                            &format!(
                                "Could not reach {}. Nothing was saved.",
                                safe_text(self.host.trim())
                            ),
                            room.saturating_sub(2),
                        ),
                        surface::foreground(),
                    ),
                ]));
                if !detail.trim().is_empty() {
                    lines.push(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(
                            surface::fit(&safe_text(detail), room.saturating_sub(2)),
                            surface::quiet(),
                        ),
                    ]));
                }
            }
            Some(MachineCheckResult::ParseError { detail, elapsed_ms }) => {
                let mut header = vec![
                    Span::raw("  "),
                    Span::styled(
                        format!("CHECKED OVER SSH · {}", format_elapsed(*elapsed_ms)),
                        surface::quiet(),
                    ),
                ];
                pad_between(
                    &mut header,
                    vec![Span::styled("× check error ", surface::fault())],
                    width,
                );
                lines.push(Line::from(header));
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled("× ", surface::fault()),
                    Span::styled(
                        surface::fit(
                            &format!(
                                "The check on {} didn't finish.",
                                safe_text(self.host.trim())
                            ),
                            room.saturating_sub(2),
                        ),
                        surface::foreground(),
                    ),
                ]));
                if !detail.trim().is_empty() {
                    lines.push(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(
                            surface::fit(&safe_text(detail), room.saturating_sub(2)),
                            surface::quiet(),
                        ),
                    ]));
                }
            }
            None => {
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled("NOT CHECKED YET", surface::quiet()),
                ]));
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        "Press ⏎ or ^T to run a read-only check over SSH before saving.",
                        surface::quiet(),
                    ),
                ]));
            }
        }
    }
}

fn field_prefix(label: &str, focused: bool) -> Vec<Span<'static>> {
    vec![
        Span::raw("  "),
        Span::styled(cell(label, LABEL_WIDTH), surface::quiet()),
        if focused {
            Span::styled("› ", surface::accent_plain())
        } else {
            Span::raw("  ")
        },
    ]
}

fn cycle_index(current: usize, len: usize, forward: bool) -> usize {
    if forward {
        (current + 1) % len
    } else {
        (current + len - 1) % len
    }
}

impl App<'_> {
    pub(super) fn open_add_machine(&mut self) {
        if !self.can_add_machines() {
            self.flash("This Snout cannot save machines");
            return;
        }
        self.panel = Panel::MachineForm(Box::new(MachineForm::new_add()));
    }

    pub(super) fn open_edit_machine(&mut self, index: usize) {
        if !self.can_add_machines() {
            self.flash("This Snout cannot save machines");
            return;
        }
        let Some(machine) = self.options.machines.get(index) else {
            return;
        };
        self.panel = Panel::MachineForm(Box::new(MachineForm::new_edit(index, machine)));
    }

    pub(super) fn machine_form_key(&mut self, key: KeyEvent) -> anyhow::Result<()> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }
        let ssh_hosts = self.options.ssh_hosts.clone();
        let Panel::MachineForm(form) = &mut self.panel else {
            return Ok(());
        };
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                let editing = form.editing;
                self.back_to_machines(editing);
            }
            (KeyCode::Up, KeyModifiers::NONE) => {
                form.field = form.field.prev();
            }
            (KeyCode::Down, KeyModifiers::NONE) => {
                form.field = form.field.next();
            }
            (KeyCode::BackTab, _) => {
                form.field = form.field.prev();
            }
            (KeyCode::Tab, _) => {
                if form.field == Field::Host {
                    let prefix = form
                        .completion_prefix
                        .clone()
                        .unwrap_or_else(|| form.host.clone());
                    if let Some(completed) =
                        complete_ssh_host(&prefix, &ssh_hosts, form.completion_index)
                    {
                        form.host = completed;
                        form.completion_prefix = Some(prefix);
                        form.completion_index += 1;
                        form.dirty_target = true;
                        form.check = None;
                        form.problem = None;
                    } else {
                        form.field = form.field.next();
                    }
                } else {
                    form.field = form.field.next();
                }
            }
            (KeyCode::Left | KeyCode::Right, KeyModifiers::NONE) => {
                let forward = key.code == KeyCode::Right;
                match form.field {
                    Field::Use => {
                        let current = MachineUse::ALL
                            .iter()
                            .position(|v| *v == form.use_for)
                            .unwrap_or(0);
                        form.use_for =
                            MachineUse::ALL[cycle_index(current, MachineUse::ALL.len(), forward)];
                    }
                    Field::When => {
                        let current = MachineWhen::ALL
                            .iter()
                            .position(|v| *v == form.when)
                            .unwrap_or(0);
                        form.when =
                            MachineWhen::ALL[cycle_index(current, MachineWhen::ALL.len(), forward)];
                    }
                    Field::Host | Field::Folder => {}
                }
            }
            (KeyCode::Char(' '), KeyModifiers::NONE)
                if matches!(form.field, Field::Use | Field::When) =>
            {
                match form.field {
                    Field::Use => {
                        let current = MachineUse::ALL
                            .iter()
                            .position(|v| *v == form.use_for)
                            .unwrap_or(0);
                        form.use_for =
                            MachineUse::ALL[cycle_index(current, MachineUse::ALL.len(), true)];
                    }
                    Field::When => {
                        let current = MachineWhen::ALL
                            .iter()
                            .position(|v| *v == form.when)
                            .unwrap_or(0);
                        form.when =
                            MachineWhen::ALL[cycle_index(current, MachineWhen::ALL.len(), true)];
                    }
                    Field::Host | Field::Folder => {}
                }
            }
            (KeyCode::Char('t'), KeyModifiers::NONE)
                if matches!(form.field, Field::Use | Field::When) =>
            {
                self.check_machine_form();
            }
            (KeyCode::Char('t'), KeyModifiers::CONTROL) => {
                self.check_machine_form();
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => match form.field {
                Field::Host => {
                    form.host.clear();
                    form.mark_target_changed();
                }
                Field::Folder => {
                    form.folder.clear();
                    form.mark_target_changed();
                }
                Field::Use | Field::When => {}
            },
            (KeyCode::Backspace, _) => match form.field {
                Field::Host => {
                    form.host.pop();
                    form.mark_target_changed();
                }
                Field::Folder => {
                    form.folder.pop();
                    form.mark_target_changed();
                }
                Field::Use | Field::When => {}
            },
            (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) => match form.field {
                Field::Host if !ch.is_whitespace() && !ch.is_control() => {
                    form.host.push(ch);
                    form.mark_target_changed();
                }
                Field::Folder if !ch.is_control() => {
                    form.folder.push(ch);
                    form.mark_target_changed();
                }
                _ => {}
            },
            (KeyCode::Enter, _) if key.kind == KeyEventKind::Press => {
                self.submit_machine_form();
            }
            _ => {}
        }
        // A changed host or folder makes a running check's answer stale.
        if matches!(&self.panel, Panel::MachineForm(form) if form.checking.is_none()) {
            self.machine_checks.stop_form();
        }
        Ok(())
    }

    fn validate_machine_form(&self, form: &MachineForm) -> Option<String> {
        let host = form.host.trim();
        if host.is_empty() {
            return Some("Enter a host from ~/.ssh/config or user@host.".to_owned());
        }
        if host.starts_with('-') || host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Some("Host cannot start with `-` or contain spaces.".to_owned());
        }
        let name = form.effective_name();
        if name.is_empty() {
            return Some("Could not derive a machine name from this host.".to_owned());
        }
        if name.eq_ignore_ascii_case(LOCAL_MACHINE_NAME) {
            return Some(format!(
                "`{LOCAL_MACHINE_NAME}` is reserved for this computer."
            ));
        }
        let duplicate = self
            .options
            .machines
            .iter()
            .enumerate()
            .any(|(index, machine)| {
                Some(index) != form.editing && machine.name.eq_ignore_ascii_case(&name)
            });
        if duplicate {
            return Some(format!(
                "Another machine is already named {}.",
                safe_text(&name)
            ));
        }
        let folder = form.folder.trim();
        if folder.is_empty() {
            return Some("Enter a folder on the machine for plan copies.".to_owned());
        }
        if folder.chars().any(char::is_control) {
            return Some("Folder path contains invalid control characters.".to_owned());
        }
        None
    }

    /// Start a read-only check of what the form holds, in the background.
    fn check_machine_form(&mut self) {
        let (problem, host, folder) = {
            let Panel::MachineForm(form) = &self.panel else {
                return;
            };
            (
                self.validate_machine_form(form),
                form.host.trim().to_owned(),
                form.folder.trim().to_owned(),
            )
        };
        let Panel::MachineForm(form) = &mut self.panel else {
            return;
        };
        if let Some(problem) = problem {
            form.problem = Some(problem);
            return;
        }
        let Some(checker) = self.options.check_machine.as_deref() else {
            form.problem = Some("SSH checks are not available here.".to_owned());
            return;
        };
        form.checking = Some(self.machine_checks.start_form(checker, host, folder));
        form.problem = None;
    }

    /// The form's check finished. A result for an older host or folder, or
    /// for a form already closed, is dropped.
    pub(super) fn form_checked(&mut self, id: u64, result: MachineCheckResult) {
        let Panel::MachineForm(form) = &mut self.panel else {
            return;
        };
        if form.checking != Some(id) {
            return;
        }
        form.checking = None;
        form.dirty_target =
            !matches!(&result, MachineCheckResult::Ready(report) if report.known_host);
        form.check = Some(result);
        form.problem = None;
        if std::mem::take(&mut form.save_when_checked) && form.ready_report().is_some() {
            self.save_machine_form();
        }
    }

    fn submit_machine_form(&mut self) {
        let Panel::MachineForm(form) = &self.panel else {
            return;
        };
        if let Some(problem) = self.validate_machine_form(form) {
            if let Panel::MachineForm(form) = &mut self.panel {
                form.problem = Some(problem);
            }
            return;
        }
        if form.checking.is_some() {
            // Enter again while checking: save once it passes.
            let editing = form.editing.is_some();
            if let Panel::MachineForm(form) = &mut self.panel {
                form.save_when_checked = editing;
            }
            return;
        }
        let needs_check = if form.editing.is_some() && !form.dirty_target {
            false
        } else {
            form.dirty_target || form.ready_report().is_none()
        };
        if needs_check {
            // On add, the results show first and a second Enter saves. On an
            // edit, a passing check saves straight away.
            let editing = form.editing.is_some();
            self.check_machine_form();
            if let Panel::MachineForm(form) = &mut self.panel
                && form.checking.is_some()
            {
                form.save_when_checked = editing;
            }
            return;
        }
        self.save_machine_form();
    }

    fn save_machine_form(&mut self) {
        let Panel::MachineForm(form) = &self.panel else {
            return;
        };
        let (draft, report, editing) = (form.draft(), form.ready_report().cloned(), form.editing);
        let Some(store) = self.machine_store else {
            if let Panel::MachineForm(form) = &mut self.panel {
                form.problem = Some("This Snout cannot save machines.".to_owned());
            }
            return;
        };
        let now = SystemTime::now();

        let saved = match editing {
            None => {
                let Some(report) = report else {
                    return;
                };
                store.add(&draft, &report).map(|mut machine| {
                    machine.apply_check(MachineCheckResult::Ready(report), now);
                    let index = self.options.machines.len();
                    self.options.machines.push(machine);
                    (index, "Added")
                })
            }
            Some(index) => store
                .update(index, &draft, report.as_ref())
                .map(|mut machine| {
                    match (self.options.machines.get(index), report) {
                        // Same host and folder, nothing checked again: the old
                        // status still holds.
                        (Some(earlier), _)
                            if earlier.host == machine.host && earlier.folder == machine.folder =>
                        {
                            machine.keep_status(earlier);
                        }
                        (_, Some(report)) => {
                            machine.apply_check(MachineCheckResult::Ready(report), now);
                        }
                        (_, None) => {}
                    }
                    if let Some(slot) = self.options.machines.get_mut(index) {
                        *slot = machine;
                    }
                    (index, "Saved")
                }),
        };
        match saved {
            Ok((index, verb)) => {
                let name = draft.name;
                let answered = match self.options.machines.get(index) {
                    Some(machine) if machine.last_answered == Some(now) => {
                        store.answered(&name, now)
                    }
                    _ => Ok(()),
                };
                self.back_to_machines(Some(index));
                match answered {
                    Ok(()) => self.flash(format!("{verb} {name}")),
                    Err(error) => self.flash(format!(
                        "{verb} {name}, but Snout couldn't note when it answered: {error}"
                    )),
                }
            }
            Err(error) => {
                if let Panel::MachineForm(form) = &mut self.panel {
                    form.problem = Some(error.to_string());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::machines::{
        LocalMachine, LocalPower, Machine, MachineCheckReport, MachineRemoteReport, MachineStore,
        MachineToolReport, SshHostOption,
    };

    #[derive(Default)]
    struct TestMachineStore {
        added: RefCell<Vec<MachineDraft>>,
        updated: RefCell<Vec<(usize, MachineDraft)>>,
        removed: RefCell<Vec<usize>>,
    }

    impl MachineStore for TestMachineStore {
        fn add(&self, draft: &MachineDraft, check: &MachineCheckReport) -> anyhow::Result<Machine> {
            self.added.borrow_mut().push(draft.clone());
            Ok(Machine {
                name: draft.name.clone(),
                host: draft.host.clone(),
                address: format!("mambisi@{}", draft.host),
                folder: draft.folder.clone(),
                use_for: draft.use_for,
                when: draft.when,
                offline: false,
                last_answered: Some(SystemTime::now()),
                check: Some(check.clone()),
                check_error: None,
                unknown_host_key: false,
                parse_error: None,
            })
        }

        fn update(
            &self,
            index: usize,
            draft: &MachineDraft,
            check: Option<&MachineCheckReport>,
        ) -> anyhow::Result<Machine> {
            self.updated.borrow_mut().push((index, draft.clone()));
            Ok(Machine {
                name: draft.name.clone(),
                host: draft.host.clone(),
                address: format!("mambisi@{}", draft.host),
                folder: draft.folder.clone(),
                use_for: draft.use_for,
                when: draft.when,
                offline: false,
                last_answered: Some(SystemTime::now()),
                check: check.cloned(),
                check_error: None,
                unknown_host_key: false,
                parse_error: None,
            })
        }

        fn remove(&self, index: usize) -> anyhow::Result<()> {
            self.removed.borrow_mut().push(index);
            Ok(())
        }
    }

    fn sample_report() -> MachineCheckReport {
        MachineCheckReport {
            os: "Ubuntu 24.04".to_owned(),
            cores: 16,
            memory_bytes: 62 * 1024 * 1024 * 1024,
            disk_free_bytes: 410 * 1024 * 1024 * 1024,
            load_1m: 0.4,
            gpu: None,
            active_plans: 0,
            tools: vec![
                MachineToolReport {
                    name: "git".to_owned(),
                    found: true,
                    version: Some("2.49".to_owned()),
                },
                MachineToolReport {
                    name: "cargo".to_owned(),
                    found: true,
                    version: Some("1.95".to_owned()),
                },
                MachineToolReport {
                    name: "node".to_owned(),
                    found: true,
                    version: Some("22".to_owned()),
                },
                MachineToolReport {
                    name: "pnpm".to_owned(),
                    found: true,
                    version: Some("10".to_owned()),
                },
                MachineToolReport {
                    name: "rsync".to_owned(),
                    found: true,
                    version: None,
                },
                MachineToolReport {
                    name: "ast-grep".to_owned(),
                    found: false,
                    version: None,
                },
                MachineToolReport {
                    name: "sh".to_owned(),
                    found: true,
                    version: None,
                },
            ],
            remotes: vec![MachineRemoteReport {
                target: "github.com".to_owned(),
                reachable: false,
            }],
            has_sudo: false,
            known_host: true,
            elapsed_ms: 1800,
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// Let every running check finish and reach the app, as the event loop does.
    async fn settle(app: &mut App<'_>) {
        while !app.machine_checks.is_idle() {
            let finished = app.machine_checks.next().await;
            app.machine_checked(finished);
        }
    }

    fn render_rows(app: &mut App<'_>, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let mut links = crate::terminal::links::Links::default();
        terminal
            .draw(|frame| {
                super::super::view::draw(frame, app, &mut links);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    #[tokio::test]
    async fn machines_panel_renders_here_ready_offline_and_rule_failure_card() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.local_machine = LocalMachine {
            host_label: "laptop".to_owned(),
            summary: "8 cores · 16 GB · 38 GB free".to_owned(),
            power: LocalPower::OnPower,
        };
        let mut busy_report = sample_report();
        busy_report.load_1m = 16.0;
        app.options.machines = vec![
            Machine {
                name: "build-box".to_owned(),
                host: "build-box".to_owned(),
                address: "mambisi@build-box".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Build,
                when: MachineWhen::Idle,
                offline: false,
                last_answered: Some(SystemTime::now()),
                check: Some(busy_report),
                check_error: None,
                unknown_host_key: false,
                parse_error: None,
            },
            Machine {
                name: "gpu-1".to_owned(),
                host: "gpu-1".to_owned(),
                address: "ops@gpu-1.lan".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Run,
                when: MachineWhen::Idle,
                offline: false,
                last_answered: Some(SystemTime::now()),
                check: Some(MachineCheckReport {
                    gpu: Some("RTX 4090".to_owned()),
                    cores: 8,
                    disk_free_bytes: 1_319_413_953_331,
                    ..sample_report()
                }),
                check_error: None,
                unknown_host_key: false,
                parse_error: None,
            },
            Machine {
                name: "mini".to_owned(),
                host: "mini".to_owned(),
                address: "pi@mini.local".to_owned(),
                folder: "~/snout-work".to_owned(),
                use_for: MachineUse::Run,
                when: MachineWhen::Always,
                offline: true,
                last_answered: Some(SystemTime::now() - Duration::from_secs(3 * 86_400)),
                check: None,
                check_error: Some("connection refused".to_owned()),
                unknown_host_key: false,
                parse_error: None,
            },
        ];

        app.open_machines();
        let screen = render_rows(&mut app, 120, 24).join("\n");
        assert!(screen.contains("Machines"), "{screen}");
        assert!(screen.contains("2 ready · 1 offline"), "{screen}");
        assert!(screen.contains("+ Add machine"), "{screen}");
        assert!(screen.contains("HERE"), "{screen}");
        assert!(screen.contains("this computer"), "{screen}");
        assert!(screen.contains("plans · commits · pushes"), "{screen}");
        assert!(screen.contains("READY"), "{screen}");
        assert!(screen.contains("build-box"), "{screen}");
        assert!(screen.contains("mambisi@build-box"), "{screen}");
        assert!(screen.contains("busy · load 16 of 16"), "{screen}");
        assert!(
            screen.contains("build-box is busy, load 16 of 16,"),
            "{screen}"
        );
        assert!(screen.contains("and its rule is when idle."), "{screen}");
        assert!(screen.contains("gpu-1"), "{screen}");
        assert!(screen.contains("RTX 4090 · 1.2 TB"), "{screen}");
        assert!(screen.contains("OFFLINE"), "{screen}");
        assert!(screen.contains("mini"), "{screen}");
        assert!(screen.contains("last answered 3d ago"), "{screen}");
        assert!(screen.contains("no answer"), "{screen}");
        assert!(screen.contains("↑↓ move"), "{screen}");
        assert!(screen.contains("t test"), "{screen}");
    }

    #[tokio::test]
    async fn add_machine_completes_ssh_host_checks_and_saves_only_after_check() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.ssh_hosts = vec![
            SshHostOption {
                alias: "build-box".to_owned(),
                address: "mambisi@build-box".to_owned(),
            },
            SshHostOption {
                alias: "gpu-1".to_owned(),
                address: "ops@gpu-1.lan".to_owned(),
            },
        ];
        app.options.check_machine = Some(Box::new(|host, folder| {
            Box::pin(async move {
                assert_eq!(host, "build-box");
                assert_eq!(folder, "~/snout-work");
                MachineCheckResult::Ready(sample_report())
            })
        }));

        app.open_machines();
        app.machines_key(press(KeyCode::Char('a'))).unwrap();
        assert!(matches!(app.panel, Panel::MachineForm(_)));

        // Type `bu` then Tab completes `build-box` from `~/.ssh/config`.
        app.machine_form_key(press(KeyCode::Char('b'))).unwrap();
        app.machine_form_key(press(KeyCode::Char('u'))).unwrap();
        app.machine_form_key(press(KeyCode::Tab)).unwrap();
        if let Panel::MachineForm(form) = &app.panel {
            assert_eq!(form.host, "build-box");
            assert_eq!(form.folder, "~/snout-work");
            assert_eq!(form.use_for, MachineUse::Build);
            assert_eq!(form.when, MachineWhen::Idle);
        } else {
            panic!("expected machine form");
        }

        // First Enter checks over SSH without saving yet. The check runs in
        // the background, so the key returns at once.
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        assert!(store.added.borrow().is_empty());
        let screen = render_rows(&mut app, 120, 20).join("\n");
        assert!(screen.contains("CHECKING OVER SSH"), "{screen}");
        settle(&mut app).await;

        let screen = render_rows(&mut app, 120, 20).join("\n");
        assert!(screen.contains("Add a machine"), "{screen}");
        assert!(screen.contains("host · use · check"), "{screen}");
        assert!(screen.contains("from ~/.ssh/config"), "{screen}");
        assert!(screen.contains("CHECKED OVER SSH · 1.8s"), "{screen}");
        assert!(screen.contains("✓ known host"), "{screen}");
        assert!(
            screen.contains("Ubuntu 24.04 · 16 cores · 62 GB · 410 GB free · load 0.4 of 16"),
            "{screen}"
        );
        assert!(screen.contains("✓ git 2.49"), "{screen}");
        assert!(screen.contains("✓ cargo 1.95"), "{screen}");
        assert!(screen.contains("✓ node 22"), "{screen}");
        assert!(screen.contains("✓ pnpm 10"), "{screen}");
        assert!(screen.contains("✓ rsync"), "{screen}");
        assert!(screen.contains("× ast-grep"), "{screen}");
        assert!(screen.contains("× reaches github.com"), "{screen}");
        assert!(screen.contains("× sudo"), "{screen}");

        // Second Enter saves and returns to `/machines`.
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        assert_eq!(store.added.borrow().len(), 1);
        assert_eq!(store.added.borrow()[0].name, "build-box");
        assert_eq!(app.options.machines.len(), 1);
        assert!(matches!(app.panel, Panel::Machines(_)));
    }

    #[tokio::test]
    async fn unknown_host_key_stops_add_and_never_saves() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.check_machine = Some(Box::new(|_, _| {
            Box::pin(async move {
                MachineCheckResult::UnknownHostKey {
                    detail: "Host key verification failed.".to_owned(),
                    elapsed_ms: 300,
                }
            })
        }));

        app.open_add_machine();
        for ch in "new-box".chars() {
            app.machine_form_key(press(KeyCode::Char(ch))).unwrap();
        }
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        settle(&mut app).await;
        // Pressing Enter a second time still refuses to save.
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        settle(&mut app).await;
        assert!(store.added.borrow().is_empty());
        assert!(matches!(app.panel, Panel::MachineForm(_)));

        let screen = render_rows(&mut app, 110, 18).join("\n");
        assert!(screen.contains("host key not in known_hosts"), "{screen}");
        assert!(
            screen.contains("Snout never accepts a new host key"),
            "{screen}"
        );
    }

    #[tokio::test]
    async fn form_navigates_radio_options_and_list_confirms_removal_and_tests() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.machines = vec![Machine {
            name: "build-box".to_owned(),
            host: "build-box".to_owned(),
            address: "mambisi@build-box".to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Always,
            offline: false,
            last_answered: None,
            check: Some(sample_report()),
            check_error: None,
            unknown_host_key: false,
            parse_error: None,
        }];
        app.options.check_machine = Some(Box::new(|_, _| {
            Box::pin(async move {
                MachineCheckResult::Offline {
                    detail: "Connection refused".to_owned(),
                }
            })
        }));

        app.open_machines();
        // Press `t` to test selected machine -> transitions to offline.
        app.machines_key(press(KeyCode::Char('t'))).unwrap();
        assert!(app.machine_checks.checking("build-box"));
        settle(&mut app).await;
        assert!(app.options.machines[0].offline);

        // Press Enter to edit, switch Use -> Both and When -> OnBattery, save without rechecking.
        app.machines_key(press(KeyCode::Enter)).unwrap();
        assert!(matches!(app.panel, Panel::MachineForm(_)));
        app.machine_form_key(press(KeyCode::Down)).unwrap(); // Folder
        app.machine_form_key(press(KeyCode::Down)).unwrap(); // Use
        app.machine_form_key(press(KeyCode::Right)).unwrap(); // Run
        app.machine_form_key(press(KeyCode::Right)).unwrap(); // Both
        app.machine_form_key(press(KeyCode::Down)).unwrap(); // When
        app.machine_form_key(press(KeyCode::Left)).unwrap(); // OnBattery (from Always -> wrap left)
        if let Panel::MachineForm(form) = &app.panel {
            assert_eq!(form.use_for, MachineUse::Both);
            assert_eq!(form.when, MachineWhen::OnBattery);
        }
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        assert_eq!(store.updated.borrow().len(), 1);
        assert_eq!(store.updated.borrow()[0].1.use_for, MachineUse::Both);
        assert_eq!(store.updated.borrow()[0].1.when, MachineWhen::OnBattery);
        // Same host and folder: the edit keeps what the last check said.
        assert!(app.options.machines[0].offline);
        assert_eq!(app.options.machines[0].name, "build-box");

        // Confirm removal requires two `d` presses.
        app.machines_key(press(KeyCode::Char('d'))).unwrap();
        assert_eq!(app.options.machines.len(), 1);
        app.machines_key(press(KeyCode::Char('d'))).unwrap();
        assert!(app.options.machines.is_empty());
        assert_eq!(*store.removed.borrow(), [0]);
    }

    #[tokio::test]
    async fn slash_machines_opens_panel_and_narrow_screens_never_panic() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.local_machine = LocalMachine {
            host_label: "laptop".to_owned(),
            summary: "8 cores · 16 GB · 38 GB free".to_owned(),
            power: LocalPower::OnPower,
        };
        app.options.machines = vec![Machine {
            name: "battery-box".to_owned(),
            host: "battery-box".to_owned(),
            address: "user@battery-box".to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::OnBattery,
            offline: false,
            last_answered: Some(SystemTime::now()),
            check: Some(sample_report()),
            check_error: None,
            unknown_host_key: false,
            parse_error: None,
        }];

        app.run_command(super::super::BuiltIn::Machines, "")
            .await
            .unwrap();
        assert!(matches!(app.panel, Panel::Machines(_)));

        let screen = render_rows(&mut app, 100, 18).join("\n");
        assert!(screen.contains("on power"), "{screen}");
        assert!(screen.contains("This computer is on power,"), "{screen}");
        assert!(
            screen.contains("and battery-box's rule is when this computer is on battery."),
            "{screen}"
        );

        // Narrow and tiny terminals must render both list and form without panicking.
        for (width, height) in [(60, 16), (40, 12), (10, 6)] {
            let _ = render_rows(&mut app, width, height);
        }
        app.open_add_machine();
        for (width, height) in [(80, 16), (40, 12), (10, 6)] {
            let _ = render_rows(&mut app, width, height);
        }
    }

    fn saved(name: &str, check: Option<MachineCheckReport>) -> Machine {
        Machine {
            name: name.to_owned(),
            host: name.to_owned(),
            address: name.to_owned(),
            folder: "~/snout-work".to_owned(),
            use_for: MachineUse::Build,
            when: MachineWhen::Always,
            offline: false,
            last_answered: None,
            check,
            check_error: None,
            unknown_host_key: false,
            parse_error: None,
        }
    }

    /// A host that never answers.
    fn silent_checker() -> Box<crate::machines::MachineChecker> {
        Box::new(|_, _| {
            Box::pin(std::future::pending()) as Pin<Box<dyn Future<Output = MachineCheckResult>>>
        })
    }

    #[tokio::test]
    async fn a_host_that_never_answers_leaves_the_keys_free_and_esc_drops_it() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.check_machine = Some(silent_checker());

        app.open_add_machine();
        for ch in "slow-box".chars() {
            app.machine_form_key(press(KeyCode::Char(ch))).unwrap();
        }
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        assert!(
            app.machine_checks.form_running(),
            "the check runs beside the keys"
        );
        // Typing goes on while the check runs, and makes its answer stale.
        app.machine_form_key(press(KeyCode::Char('2'))).unwrap();
        assert!(
            !app.machine_checks.form_running(),
            "a changed host stops the check"
        );
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        assert!(app.machine_checks.form_running());
        app.machine_form_key(press(KeyCode::Esc)).unwrap();
        assert!(!app.machine_checks.form_running(), "Esc stops the check");
        // The stopped checks drain without reporting anything.
        settle(&mut app).await;
        assert!(matches!(app.panel, Panel::Machines(_)));
        assert!(store.added.borrow().is_empty());
    }

    #[tokio::test]
    async fn unchecked_machines_are_checked_on_open_and_never_listed_as_ready() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.check_machine = Some(silent_checker());
        app.options.machines = vec![
            saved("build-box", None),
            saved("gpu-1", Some(sample_report())),
        ];

        app.open_machines();
        assert!(app.machine_checks.checking("build-box"));
        assert!(
            !app.machine_checks.checking("gpu-1"),
            "checked machines wait for t"
        );
        let screen = render_rows(&mut app, 120, 20).join("\n");
        assert!(screen.contains("1 ready · 1 checking"), "{screen}");
        assert!(screen.contains("CHECKING"), "{screen}");
        assert!(screen.contains("checking…"), "{screen}");

        // Opening again doesn't start a second check for the same machine.
        app.open_machines();
        app.machines_key(press(KeyCode::Down)).unwrap();
        app.machines_key(press(KeyCode::Char('t'))).unwrap();
        assert_eq!(
            app.flash.as_ref().map(|flash| flash.text.as_str()),
            Some("build-box is being checked")
        );
    }

    #[tokio::test]
    async fn an_edit_that_moves_to_another_host_takes_its_name_and_hints_match_the_field() {
        let store = TestMachineStore::default();
        let mut app = super::super::tests::test_app();
        app.machine_store = Some(&store);
        app.options.machines = vec![saved("build-box", Some(sample_report()))];
        app.options.check_machine = Some(Box::new(|_, _| {
            Box::pin(async { MachineCheckResult::Ready(sample_report()) })
        }));

        app.open_edit_machine(0);
        let screen = render_rows(&mut app, 120, 20).join("\n");
        assert!(screen.contains("^T check again"), "{screen}");
        for _ in 0.."build-box".len() {
            app.machine_form_key(press(KeyCode::Backspace)).unwrap();
        }
        for ch in "gpu-2".chars() {
            app.machine_form_key(press(KeyCode::Char(ch))).unwrap();
        }
        // `t` in Host is a letter, not a check.
        app.machine_form_key(press(KeyCode::Char('t'))).unwrap();
        app.machine_form_key(press(KeyCode::Backspace)).unwrap();
        assert!(app.machine_checks.is_idle());

        // Enter on an edit checks, then saves once the check passes.
        app.machine_form_key(press(KeyCode::Enter)).unwrap();
        settle(&mut app).await;
        assert_eq!(store.updated.borrow().len(), 1);
        assert_eq!(store.updated.borrow()[0].1.name, "gpu-2");
        assert_eq!(app.options.machines[0].name, "gpu-2");
        assert!(app.options.machines[0].last_answered.is_some());
        assert!(matches!(app.panel, Panel::Machines(_)));
    }
}
