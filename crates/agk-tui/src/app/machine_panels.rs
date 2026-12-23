//! `/machines`: list of computers a plan may use over SSH (Board 15, Step A),
//! plus rule-failure card rendering (Board 15, Step D).

use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::machine_checks::CheckFor;
use super::picker::{Input, Picker};
use super::{App, MenuClick, Panel, PickerPanel};
use crate::machines::{Machine, MachineCheckResult, MachineRuleIssue};
use crate::surface;
use crate::text::safe_text;
use crate::ui::{
    keys::Keys,
    pane::Pane,
    section::pad_between,
    table::{cell, choice},
};

/// `/machines` list panel state.
pub(super) struct Machines {
    pub picker: Picker,
    /// Machine index awaiting a second `d` press to confirm removal.
    pub confirm: Option<usize>,
}

impl Machines {
    pub fn at(index: usize) -> Self {
        Self {
            picker: Picker::at(index),
            confirm: None,
        }
    }
}

/// Indices into `app.options.machines`, by what the last check said.
#[derive(Default)]
pub(super) struct Groups {
    /// Answered, with a report.
    pub ready: Vec<usize>,
    /// Not checked yet in this run: neither ready nor offline.
    pub unchecked: Vec<usize>,
    pub offline: Vec<usize>,
}

impl Groups {
    fn is_empty(&self) -> bool {
        self.ready.is_empty() && self.unchecked.is_empty() && self.offline.is_empty()
    }

    fn len(&self) -> usize {
        self.ready.len() + self.unchecked.len() + self.offline.len()
    }
}

pub(super) fn ordered_machines(app: &App<'_>) -> Groups {
    let mut groups = Groups::default();
    for (index, machine) in app.options.machines.iter().enumerate() {
        if machine.offline {
            groups.offline.push(index);
        } else if machine.check.is_some() {
            groups.ready.push(index);
        } else {
            groups.unchecked.push(index);
        }
    }
    groups
}

/// Flat selectable list of machine indices in visual order.
fn selectable_machines(app: &App<'_>) -> Vec<usize> {
    let groups = ordered_machines(app);
    let mut all = groups.ready;
    all.extend(groups.unchecked);
    all.extend(groups.offline);
    all
}

/// Render a rule-failure card with a subtle left border, matching Board Step D.
pub(crate) fn render_rule_failure_card(
    heading: Option<&str>,
    body: &[String],
    hint: Option<(&str, &str)>,
    width: u16,
) -> Vec<Line<'static>> {
    let room = usize::from(width).saturating_sub(6);
    let mut lines = Vec::new();
    if let Some(title) = heading {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled("▌ ", surface::dim()),
            Span::styled("↩ ", surface::accent_plain()),
            Span::styled(surface::fit(&safe_text(title), room), surface::foreground()),
        ]));
    }
    for line in body {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled("▌ ", surface::dim()),
            Span::styled(surface::fit(&safe_text(line), room), surface::quiet()),
        ]));
    }
    if let Some((key, action)) = hint {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled("▌ ", surface::dim()),
            Span::styled(key.to_owned(), surface::foreground()),
            Span::styled(format!(" {}", safe_text(action)), surface::quiet()),
        ]));
    }
    lines
}

fn section_label(title: &str) -> Line<'static> {
    Line::from(vec![
        Span::raw("  "),
        Span::styled(title.to_uppercase(), surface::quiet()),
    ])
}

impl Machines {
    pub fn render(&self, frame: &mut Frame<'_>, app: &App<'_>) -> Vec<(Rect, MenuClick)> {
        let groups = ordered_machines(app);
        let width = frame.area().width.saturating_sub(4);
        let adding = usize::from(app.can_add_machines());
        let total_rows = adding + groups.len();
        let selected = self.picker.selected.min(total_rows.saturating_sub(1));

        let room = usize::from(width).saturating_sub(2);
        let wide = room >= 104;
        let medium = !wide && room >= 72;

        let mut lines = Vec::new();
        let mut rows = Vec::new();

        if let Some(problem) = &app.options.machines_problem {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("× ", surface::fault()),
                Span::styled(
                    surface::fit(&safe_text(problem), usize::from(width).saturating_sub(4)),
                    surface::foreground(),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(
                    "Nothing is saved over it. Fix the file, then open Snout again.",
                    surface::quiet(),
                ),
            ]));
            lines.push(Line::default());
        }

        // `+ Add machine` row first (Board Step A).
        if adding == 1 {
            let mut spans = vec![
                Span::styled("+ ", surface::accent()),
                Span::styled(
                    "Add machine",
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
            lines.push(Line::default());
        }

        // `HERE` section: this computer is always first (Note 1).
        lines.push(section_label("here"));
        lines.push(local_row(app, width, wide, medium));

        let mut row_cursor = adding;
        let mut selected_machine: Option<&Machine> = None;

        let checking_any = groups.unchecked.iter().any(|index| {
            app.machine_checks
                .checking(&app.options.machines[*index].name)
        });
        let sections = [
            ("ready", &groups.ready),
            (
                if checking_any {
                    "checking"
                } else {
                    "not checked"
                },
                &groups.unchecked,
            ),
            ("offline", &groups.offline),
        ];
        for (title, indices) in sections {
            if indices.is_empty() {
                continue;
            }
            lines.push(Line::default());
            lines.push(section_label(title));
            for machine_idx in indices {
                let machine = &app.options.machines[*machine_idx];
                let is_selected = row_cursor == selected;
                if is_selected {
                    selected_machine = Some(machine);
                }
                rows.push((lines.len(), row_cursor));
                lines.push(machine_row(
                    machine,
                    app.options.local_machine.power,
                    app.machine_checks.checking(&machine.name),
                    is_selected,
                    width,
                    wide,
                    medium,
                ));
                row_cursor += 1;
            }
        }

        // Delete confirmation or rule-failure card for the selected machine.
        if let Some(machine_idx) = self.confirm
            && let Some(machine) = app.options.machines.get(machine_idx)
        {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled("× ", surface::fault()),
                Span::styled(
                    format!("Remove {}?", safe_text(&machine.name)),
                    surface::foreground().add_modifier(Modifier::BOLD),
                ),
                Span::styled("   Press d again.", surface::quiet()),
            ]));
        } else if let Some(machine) = selected_machine
            && let Some(issue) = machine.rule_issue(app.options.local_machine.power)
        {
            lines.push(Line::default());
            let card_lines = issue.card_lines(&machine.name);
            lines.extend(render_rule_failure_card(None, &card_lines, None, width));
        }

        let keys = if self.confirm.is_some() {
            Keys::new(&[("d", "remove for good"), ("esc", "keep it")])
        } else if adding == 1 {
            Keys::new(&[
                ("↑↓", "move"),
                ("⏎", "edit"),
                ("a", "add"),
                ("t", "test"),
                ("d", "remove"),
                ("esc", "close"),
            ])
        } else {
            Keys::new(&[("↑↓", "move"), ("t", "test"), ("esc", "close")])
        };

        let meta = if groups.is_empty() {
            "this computer only".to_owned()
        } else {
            [
                (groups.ready.len(), "ready"),
                (
                    groups.unchecked.len(),
                    if checking_any {
                        "checking"
                    } else {
                        "not checked"
                    },
                ),
                (groups.offline.len(), "offline"),
            ]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, label)| format!("{count} {label}"))
            .collect::<Vec<_>>()
            .join(" · ")
        };

        let pane = Pane::new("Machines").meta_text(meta).keys(keys);
        let area = pane.area(frame.area(), lines.len() as u16);
        let body = pane.render(frame, area);
        frame.render_widget(Paragraph::new(lines), body);

        rows.into_iter()
            .filter_map(|(line, index)| {
                let y = body.y.checked_add(line as u16)?;
                (y < body.bottom()).then_some((
                    Rect::new(body.x, y, body.width, 1),
                    MenuClick::Picker(PickerPanel::Machine, index),
                ))
            })
            .collect()
    }
}

fn local_row(app: &App<'_>, width: u16, wide: bool, medium: bool) -> Line<'static> {
    let local = &app.options.local_machine;
    let column = |text: &str, cells: usize| format!("{} ", cell(text, cells.saturating_sub(1)));
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(column("this computer", 16), surface::foreground()),
    ];
    if wide {
        spans.push(Span::styled(
            column(&safe_text(&local.host_label), 19),
            surface::quiet(),
        ));
    }
    if wide || medium {
        let summary = if local.summary.is_empty() {
            "this computer".to_owned()
        } else {
            safe_text(&local.summary)
        };
        spans.push(Span::styled(column(&summary, 32), surface::foreground()));
    }
    let remaining = usize::from(width).saturating_sub(spans.iter().map(Span::width).sum::<usize>());
    spans.push(Span::styled(
        surface::fit("plans · commits · pushes", remaining),
        surface::quiet(),
    ));
    Line::from(spans)
}

fn machine_row(
    machine: &Machine,
    local_power: crate::machines::LocalPower,
    checking: bool,
    selected: bool,
    width: u16,
    wide: bool,
    medium: bool,
) -> Line<'static> {
    let column = |text: &str, cells: usize| format!("{} ", cell(text, cells.saturating_sub(1)));
    let issue = machine.rule_issue(local_power);
    let name_style = if machine.offline {
        if selected {
            surface::quiet().add_modifier(Modifier::BOLD)
        } else {
            surface::quiet()
        }
    } else if selected {
        surface::foreground().add_modifier(Modifier::BOLD)
    } else {
        surface::foreground()
    };
    let spec_style = if machine.offline {
        surface::quiet()
    } else {
        surface::foreground()
    };
    let use_style = if selected && !machine.offline {
        surface::soft()
    } else {
        surface::quiet()
    };

    let mut spans = vec![Span::styled(
        column(&safe_text(&machine.name), 16),
        name_style,
    )];
    if wide {
        spans.push(Span::styled(
            column(&safe_text(&machine.address), 19),
            surface::quiet(),
        ));
    }
    if wide || medium {
        spans.push(Span::styled(
            column(&safe_text(&machine.spec_summary()), 32),
            spec_style,
        ));
    }
    spans.push(Span::styled(
        safe_text(&machine.use_and_when_label()),
        use_style,
    ));

    let right = row_right_spans(machine, issue.as_ref(), checking, selected);
    if !right.is_empty() {
        pad_between(&mut spans, right, width.saturating_sub(2));
    }
    choice(spans, selected, width)
}

fn row_right_spans(
    machine: &Machine,
    issue: Option<&MachineRuleIssue>,
    checking: bool,
    selected: bool,
) -> Vec<Span<'static>> {
    let mut right = Vec::new();
    if checking {
        if selected {
            right.push(Span::styled("⏎ edit   ", surface::soft()));
        }
        right.push(Span::styled("checking… ", surface::quiet()));
        return right;
    }
    if !machine.is_checked() {
        if selected {
            right.push(Span::styled("⏎ edit   ", surface::soft()));
        }
        right.push(Span::styled("t to check ", surface::quiet()));
        return right;
    }
    if machine.offline {
        if selected {
            right.push(Span::styled("⏎ edit   ", surface::soft()));
        }
        right.push(Span::styled("no answer ", surface::fault()));
        return right;
    }
    if let Some(issue) = issue {
        let style = if issue.is_fault() {
            surface::fault()
        } else if issue.is_busy() {
            surface::accent_plain()
        } else {
            surface::quiet()
        };
        right.push(Span::styled(issue.short_status(), style));
        if selected {
            right.push(Span::styled("   ⏎ edit ", surface::soft()));
        } else {
            right.push(Span::raw(" "));
        }
        return right;
    }
    if selected {
        right.push(Span::styled("⏎ edit ", surface::soft()));
    }
    right
}

impl App<'_> {
    pub(super) fn can_add_machines(&self) -> bool {
        self.machine_store.is_some() && self.options.machines_problem.is_none()
    }

    /// Open `/machines`, placing the cursor on the first saved machine (or
    /// `+ Add machine` if none are registered yet). This computer is read
    /// again, and machines not checked yet in this run are checked in the
    /// background.
    pub(super) fn open_machines(&mut self) {
        if let Some(refresh) = &self.options.refresh_local_machine {
            self.options.local_machine = refresh();
        }
        if let Some(checker) = self.options.check_machine.as_deref() {
            for machine in self.options.machines.iter().filter(|m| !m.is_checked()) {
                self.machine_checks.start_saved(
                    checker,
                    &machine.name,
                    machine.host.clone(),
                    machine.folder.clone(),
                    false,
                );
            }
        }
        let groups = ordered_machines(self);
        let initial = if self.can_add_machines() && !groups.is_empty() {
            1
        } else {
            0
        };
        self.panel = Panel::Machines(Machines::at(initial));
    }

    pub(super) fn back_to_machines(&mut self, focus_machine: Option<usize>) {
        self.machine_checks.stop_form();
        let adding = usize::from(self.can_add_machines());
        let ordered = selectable_machines(self);
        let at = focus_machine
            .and_then(|target| ordered.iter().position(|index| *index == target))
            .map(|pos| pos + adding)
            .unwrap_or_else(|| {
                if adding == 1 && !ordered.is_empty() {
                    1
                } else {
                    0
                }
            });
        self.panel = Panel::Machines(Machines::at(at));
    }

    pub(super) fn machines_key(&mut self, key: KeyEvent) -> anyhow::Result<()> {
        let adding = usize::from(self.can_add_machines());
        let ordered = selectable_machines(self);
        let count = adding + ordered.len();

        let Panel::Machines(panel) = &mut self.panel else {
            return Ok(());
        };
        if let Some(target) = panel.confirm {
            if key.kind != KeyEventKind::Press {
                return Ok(());
            }
            if key.code == KeyCode::Char('d') && key.modifiers.is_empty() {
                panel.confirm = None;
                self.remove_machine(target);
            } else {
                panel.confirm = None;
            }
            return Ok(());
        }

        let selected = panel.picker.selected.min(count.saturating_sub(1));
        let selected_machine = (selected >= adding)
            .then(|| ordered.get(selected - adding).copied())
            .flatten();

        if key.kind == KeyEventKind::Press && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('a') => {
                    self.open_add_machine();
                    return Ok(());
                }
                KeyCode::Char('t') => {
                    if let Some(index) = selected_machine {
                        self.test_saved_machine(index);
                    }
                    return Ok(());
                }
                KeyCode::Char('d') => {
                    if let Some(index) = selected_machine
                        && self.can_add_machines()
                        && let Panel::Machines(panel) = &mut self.panel
                    {
                        panel.confirm = Some(index);
                    }
                    return Ok(());
                }
                _ => {}
            }
        }

        let Panel::Machines(panel) = &mut self.panel else {
            return Ok(());
        };
        match panel.picker.key(key, count, false) {
            Input::Close => self.panel = Panel::Compose,
            Input::Activate(row) => {
                if adding == 1 && row == 0 {
                    self.open_add_machine();
                } else if let Some(index) = ordered.get(row.saturating_sub(adding)).copied() {
                    self.open_edit_machine(index);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Check a saved machine again in the background; the outcome flashes
    /// when it arrives.
    fn test_saved_machine(&mut self, index: usize) {
        let Some(machine) = self.options.machines.get(index) else {
            return;
        };
        let Some(checker) = self.options.check_machine.as_deref() else {
            self.flash("SSH checks are not available here");
            return;
        };
        let name = machine.name.clone();
        if self.machine_checks.start_saved(
            checker,
            &name,
            machine.host.clone(),
            machine.folder.clone(),
            true,
        ) {
            self.flash(format!("Checking {name}…"));
        } else {
            self.flash(format!("{name} is being checked"));
        }
    }

    /// A check finished: give it to the machine or the form that asked.
    pub(super) fn machine_checked(&mut self, finished: Option<(CheckFor, MachineCheckResult)>) {
        match finished {
            Some((CheckFor::Saved { name, announce }, result)) => {
                self.saved_machine_checked(&name, announce, result);
            }
            Some((CheckFor::Form(id), result)) => self.form_checked(id, result),
            None => {}
        }
    }

    fn saved_machine_checked(&mut self, name: &str, announce: bool, result: MachineCheckResult) {
        let Some(machine) = self
            .options
            .machines
            .iter_mut()
            .find(|machine| machine.name.eq_ignore_ascii_case(name))
        else {
            return;
        };
        let message = match &result {
            MachineCheckResult::Ready(report) => {
                format!("{name} answered ({})", report.elapsed_label())
            }
            MachineCheckResult::UnknownHostKey { .. } => {
                format!("{name}: host key not in known_hosts")
            }
            MachineCheckResult::Offline { .. } => format!("{name}: no answer"),
            MachineCheckResult::ParseError { .. } => {
                format!("{name}: the check didn't finish")
            }
        };
        let answered = matches!(result, MachineCheckResult::Ready(_));
        let now = SystemTime::now();
        machine.apply_check(result, now);
        let saved = match (answered, self.machine_store) {
            (true, Some(store)) => store.answered(name, now),
            _ => Ok(()),
        };
        if let Err(error) = saved {
            self.flash(format!(
                "{name} answered, but Snout couldn't note it: {error}"
            ));
        } else if announce {
            self.flash(message);
        }
    }

    fn remove_machine(&mut self, index: usize) {
        let Some(store) = self.machine_store else {
            self.flash("This Snout cannot save machines");
            return;
        };
        let Some(name) = self.options.machines.get(index).map(|m| m.name.clone()) else {
            return;
        };
        match store.remove(index) {
            Ok(()) => {
                self.machine_checks.stop_saved(&name);
                self.options.machines.remove(index);
                self.back_to_machines(None);
                self.flash(format!("Removed {name}"));
            }
            Err(error) => self.flash(format!("Could not remove {name}: {error}")),
        }
    }
}
