//! Ships in the side pane: each pushed branch as Snout takes it to its merge,
//! and the list of them (RFC-131, board 16).

use std::collections::HashMap;
use std::path::Path;

use agenkitty_core::plan::{RunCard, dollars};
use agenkitty_core::ship::{
    CheckState, FindingState, RemarkState, ShipCard, ShipState, ShipStatus,
};
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::click::PaneClick;
use super::runs::same_workspace;
use super::state::{Confirm, PaneTab, PlanKeyAction, PlanPane};
use super::view::{DocTarget, running_square_style, selected_background, wrap_text};
use crate::surface;
use crate::text::{safe_text, width::display_width};
use crate::ui::section::pad_between;

/// Which view of a ship its tab shows, switched with `⇥`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShipView {
    Steps,
    Diff,
    Log,
}

impl ShipView {
    const ALL: [Self; 3] = [Self::Steps, Self::Diff, Self::Log];

    fn label(self) -> &'static str {
        match self {
            Self::Steps => "Steps",
            Self::Diff => "Diff",
            Self::Log => "Log",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Steps => Self::Diff,
            Self::Diff => Self::Log,
            Self::Log => Self::Steps,
        }
    }
}

/// An open ship's tab.
#[derive(Clone, Debug)]
pub(crate) struct ShipTab {
    pub id: String,
    pub view: ShipView,
    pub scroll: usize,
    /// The finding picked with `↑↓`.
    pub picked: Option<usize>,
    /// The picked finding shows what was done about it.
    pub unfolded: bool,
    /// The words that send the picked finding back, while they are written.
    pub reply: Option<String>,
}

/// What the person does to a ship.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShipAct {
    Answer { card: u64, choice: usize },
    Pause,
    Stop,
    Reply { finding: usize, words: String },
    Edit,
    Open,
    Diff,
    Back,
}

/// What a ship's new state means for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShipNews {
    None,
    Started,
    /// It waits on the person, and didn't before.
    NeedsYou(String),
    Ready,
    Over,
    Failed(String),
}

/// The ships of this workspace as Snout last sent them.
#[derive(Default)]
pub(crate) struct ShipBook {
    pub all: HashMap<String, ShipStatus>,
    /// The branch this conversation just pushed.
    pub pushed: Option<String>,
    /// Requests out, with the ship and what they do to it.
    pub requests: Vec<(u64, String, ShipAct)>,
    /// A ship that began waiting while the person was elsewhere: `^/` shows
    /// it.
    pub waiting: Option<String>,
    /// The diff on show, or why there is none.
    pub diff: Option<(String, Result<String, String>)>,
}

impl ShipBook {
    /// Those that wait on the person first, then those at work, then the
    /// ones that ended last.
    pub(crate) fn sorted(&self) -> Vec<&ShipStatus> {
        let mut ships: Vec<_> = self.all.values().collect();
        ships.sort_by_key(|ship| {
            let rank = match ship.state {
                _ if !ship.cards.is_empty() => 0,
                ShipState::Failed => 1,
                ShipState::Reviewing | ShipState::Watching => 2,
                ShipState::Paused => 3,
                _ => 4,
            };
            let latest = ship.ended_at.unwrap_or(ship.started_at);
            (rank, std::cmp::Reverse(latest), ship.id.clone())
        });
        ships
    }

    /// Whether one of them does something now.
    pub(super) fn at_work(&self) -> bool {
        self.all
            .values()
            .any(|ship| ship.state.is_live() && ship.doing.is_some())
    }

    /// `⇡ #212 needs you` for the status line, or nothing.
    pub(crate) fn chip(&self) -> Vec<Span<'static>> {
        let open: Vec<_> = self
            .sorted()
            .into_iter()
            .filter(|ship| !ship.state.is_over())
            .collect();
        let Some(first) = open.first() else {
            return Vec::new();
        };
        let word = match first.word() {
            "reviewing" => "shipping",
            word => word,
        };
        let mut text = format!(" {} {word}", safe_text(&first.name()));
        if open.len() > 1 {
            text.push_str(&format!(" +{}", open.len() - 1));
        }
        let glyph = if first.cards.is_empty() {
            glyph_style()
        } else {
            surface::accent_plain()
        };
        vec![
            Span::styled("⇡", glyph),
            Span::styled(text, surface::quiet()),
        ]
    }
}

pub(crate) fn glyph_style() -> Style {
    surface::secondary()
}

impl PlanPane {
    fn ship_tab(&self) -> Option<&ShipTab> {
        match self.active() {
            Some(PaneTab::Ship(tab)) => Some(tab),
            _ => None,
        }
    }

    fn ship_tab_mut(&mut self) -> Option<&mut ShipTab> {
        match self.tabs.get_mut(self.active_tab) {
            Some(PaneTab::Ship(tab)) => Some(tab),
            _ => None,
        }
    }

    /// Take in a ship's state from Snout.
    pub(crate) fn ship_status(&mut self, workspace: &Path, status: ShipStatus) -> ShipNews {
        if !same_workspace(&status.workspace, workspace) {
            return ShipNews::None;
        }
        let before = self.ships.all.insert(status.id.clone(), status.clone());
        if self.ships.pushed.as_ref() == Some(&status.branch) {
            self.ships.pushed = None;
            // It opens beside the conversation, which keeps the keys.
            let focused = self.focused;
            self.open_ship(&status.id);
            self.focused = focused;
            return match status.state {
                ShipState::Failed => ShipNews::Failed(status.error.unwrap_or_default()),
                _ => ShipNews::Started,
            };
        }
        let waited = before.as_ref().is_some_and(|ship| !ship.cards.is_empty());
        if let Some(card) = status.cards.first().filter(|_| !waited) {
            let shown =
                self.open && self.focused && self.ship_tab().is_some_and(|tab| tab.id == status.id);
            if shown {
                return ShipNews::None;
            }
            if !self.focused {
                self.ships.waiting = Some(status.id);
            }
            return ShipNews::NeedsYou(card.title.clone());
        }
        // What stood so when this client came is no news.
        let Some(before) = before else {
            return ShipNews::None;
        };
        if status.ready && !before.ready && status.state == ShipState::Watching {
            return ShipNews::Ready;
        }
        match status.state {
            state if state == before.state => ShipNews::None,
            ShipState::Merged | ShipState::Closed => ShipNews::Over,
            ShipState::Failed => ShipNews::Failed(status.error.unwrap_or_default()),
            _ => ShipNews::None,
        }
    }

    /// Open (or focus) a ship's tab.
    pub(crate) fn open_ship(&mut self, id: &str) -> bool {
        if !self.ships.all.contains_key(id) {
            return false;
        }
        let at = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, PaneTab::Ship(tab) if tab.id == id));
        self.show_tab(at, || {
            PaneTab::Ship(ShipTab {
                id: id.to_owned(),
                view: ShipView::Steps,
                scroll: 0,
                picked: None,
                unfolded: false,
                reply: None,
            })
        });
        true
    }

    /// Open (or focus) the list of ships.
    pub(crate) fn open_ships(&mut self) {
        let at = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, PaneTab::Ships { .. }));
        self.show_tab(at, || PaneTab::Ships { selected: 0 });
    }

    fn show_tab(&mut self, at: Option<usize>, tab: impl FnOnce() -> PaneTab) {
        self.active_tab = at.unwrap_or_else(|| {
            self.tabs.push(tab());
            self.tabs.len() - 1
        });
        self.open = true;
        self.focused = true;
    }

    fn leave_ship(&mut self) -> PlanKeyAction {
        self.focused = false;
        self.zoomed = false;
        PlanKeyAction::FocusMain
    }

    pub(super) fn ships_key(&mut self, key: KeyEvent) -> PlanKeyAction {
        let ids: Vec<String> = self
            .ships
            .sorted()
            .into_iter()
            .map(|ship| ship.id.clone())
            .collect();
        let Some(PaneTab::Ships { selected }) = self.tabs.get_mut(self.active_tab) else {
            return PlanKeyAction::None;
        };
        *selected = (*selected).min(ids.len().saturating_sub(1));
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                *selected = (*selected + 1).min(ids.len().saturating_sub(1));
            }
            KeyCode::Enter => {
                if let Some(id) = ids.get(*selected) {
                    self.open_ship(id);
                }
            }
            KeyCode::Char('x') => self.close_active_tab(),
            KeyCode::Esc => return self.leave_ship(),
            _ => {}
        }
        PlanKeyAction::None
    }

    /// The reply line takes every key while it is open.
    pub(super) fn reply_key(&mut self, key: KeyEvent) -> Option<PlanKeyAction> {
        let tab = self.ship_tab_mut()?;
        let (id, picked) = (tab.id.clone(), tab.picked);
        let words = tab.reply.as_mut()?;
        match super::adding::line_key(words, key) {
            super::adding::LineKey::Close => tab.reply = None,
            super::adding::LineKey::Send if words.trim().is_empty() => {
                return Some(PlanKeyAction::Flash("Say what to do about it".to_owned()));
            }
            super::adding::LineKey::Send => {
                let words = tab.reply.take()?;
                let finding = picked?;
                return Some(PlanKeyAction::Ship(id, ShipAct::Reply { finding, words }));
            }
            super::adding::LineKey::Typed => {}
        }
        Some(PlanKeyAction::None)
    }

    /// Text pasted into the reply line, as one line.
    pub(super) fn paste_reply(&mut self, text: &str) -> bool {
        let Some(words) = self.ship_tab_mut().and_then(|tab| tab.reply.as_mut()) else {
            return false;
        };
        words.push_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
        true
    }

    pub(super) fn show_ship_view(&mut self, wanted: ShipView) -> PlanKeyAction {
        let Some(tab) = self.ship_tab_mut() else {
            return PlanKeyAction::None;
        };
        tab.view = wanted;
        tab.scroll = 0;
        if wanted == ShipView::Diff {
            return PlanKeyAction::Ship(tab.id.clone(), ShipAct::Diff);
        }
        PlanKeyAction::None
    }

    pub(super) fn ship_key(&mut self, key: KeyEvent, armed: Option<Confirm>) -> PlanKeyAction {
        let Some(ship) = self
            .ship_tab()
            .and_then(|tab| self.ships.all.get(&tab.id))
            .cloned()
        else {
            // Snout hasn't said how it stands.
            if key.code == KeyCode::Char('x') {
                self.close_active_tab();
            }
            return PlanKeyAction::None;
        };
        let act = |act: ShipAct| PlanKeyAction::Ship(ship.id.clone(), act);
        let Some(tab) = self.ship_tab_mut() else {
            return PlanKeyAction::None;
        };
        let picks = tab.view == ShipView::Steps && !ship.findings.is_empty();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') if picks && tab.picked.is_some() => {
                tab.picked = tab.picked.and_then(|at| at.checked_sub(1));
                tab.unfolded = false;
            }
            KeyCode::Down | KeyCode::Char('j')
                if picks && tab.picked.map_or(0, |at| at + 1) < ship.findings.len() =>
            {
                tab.picked = Some(tab.picked.map_or(0, |at| at + 1));
                tab.unfolded = false;
            }
            KeyCode::Up | KeyCode::Char('k') => tab.scroll = tab.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => tab.scroll = tab.scroll.saturating_add(1),
            KeyCode::PageUp => tab.scroll = tab.scroll.saturating_sub(10),
            KeyCode::PageDown => tab.scroll = tab.scroll.saturating_add(10),
            KeyCode::Home => tab.scroll = 0,
            KeyCode::End => tab.scroll = usize::MAX,
            KeyCode::Tab => {
                let next = tab.view.next();
                return self.show_ship_view(next);
            }
            KeyCode::Enter if picks && tab.picked.is_some() => tab.unfolded = !tab.unfolded,
            KeyCode::Char('r') if picks => {
                if !ship.state.is_live() {
                    return PlanKeyAction::Flash("Carry it on with p first".to_owned());
                }
                if tab.picked.is_none() {
                    return PlanKeyAction::Flash("Pick a finding with ↑↓ first".to_owned());
                }
                tab.reply = Some(String::new());
            }
            KeyCode::Char(digit @ '1'..='9') if !ship.cards.is_empty() => {
                let choice = digit.to_digit(10).unwrap_or_default() as usize;
                let card = &ship.cards[0];
                if choice > card.choices.len() {
                    return PlanKeyAction::Flash(format!("There is no choice {choice}"));
                }
                return act(ShipAct::Answer {
                    card: card.id,
                    choice,
                });
            }
            KeyCode::Char('p') if !matches!(ship.state, ShipState::Merged | ShipState::Closed) => {
                return act(ShipAct::Pause);
            }
            KeyCode::Char('S') if !ship.state.is_over() => {
                if armed == Some(Confirm::Stop(ship.id.clone())) {
                    return act(ShipAct::Stop);
                }
                self.confirm = Some(Confirm::Stop(ship.id.clone()));
                return PlanKeyAction::Flash(
                    "S again stops watching · the branch and pull request stay".to_owned(),
                );
            }
            KeyCode::Char('e') if ship.pull_request.is_some() && !ship.state.is_over() => {
                return act(ShipAct::Edit);
            }
            KeyCode::Char('o') if ship.pull_request.is_some() => return act(ShipAct::Open),
            KeyCode::Char('b') if ship.state.is_over() && !ship.base.is_empty() => {
                return act(ShipAct::Back);
            }
            KeyCode::Char('l') => self.open_ships(),
            KeyCode::Char('x') => self.close_active_tab(),
            KeyCode::Esc => return self.leave_ship(),
            _ => {}
        }
        PlanKeyAction::None
    }

    /// The name of the active ship's tab.
    pub(super) fn ship_title(&self, tab: &ShipTab) -> String {
        match self.ships.all.get(&tab.id) {
            Some(ship) if ship.pull_request.is_some() => {
                format!("Ship · {}", safe_text(&ship.name()))
            }
            Some(ship) => format!("Ship · {}", safe_text(&ship.branch)),
            None => "Ship".to_owned(),
        }
    }

    /// The keys that do something for the ship on show.
    pub(super) fn ship_hints(&self, tab: &ShipTab) -> Vec<(&'static str, &'static str)> {
        if tab.reply.is_some() {
            return vec![("⏎", "send it back"), ("esc", "close")];
        }
        let Some(ship) = self.ships.all.get(&tab.id) else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        if !ship.cards.is_empty() {
            keys.push(("1-9", "answer"));
        }
        if tab.view == ShipView::Steps && tab.picked.is_some() {
            keys.push(("⏎", if tab.unfolded { "fold" } else { "open" }));
            if ship.state.is_live() {
                keys.push(("r", "reply"));
            }
        }
        if ship.state.is_over() && !ship.base.is_empty() {
            keys.push(("b", "back to base"));
        }
        match ship.state {
            ShipState::Reviewing | ShipState::Watching => keys.push(("p", "pause")),
            ShipState::Paused | ShipState::Failed | ShipState::Stopped => {
                keys.push(("p", "carry on"));
            }
            ShipState::Merged | ShipState::Closed => {}
        }
        keys.push(("⇥", "view"));
        if ship.pull_request.is_some() {
            keys.push(("o", "open"));
            if !ship.state.is_over() {
                keys.push(("e", "edit"));
            }
        }
        if !ship.state.is_over() {
            keys.push(("S", "stop"));
        }
        keys
    }
}

/// Draw the list of ships into `area`.
pub(super) fn render_ships(
    frame: &mut Frame<'_>,
    book: &ShipBook,
    selected: usize,
    area: Rect,
    hits: &mut Vec<(Rect, PaneClick)>,
) {
    let width = usize::from(area.width).saturating_sub(3);
    let ships = book.sorted();
    if ships.is_empty() {
        let lines: Vec<_> = [
            "",
            " Nothing shipped yet",
            "",
            " /ship commits your work, pushes it and watches",
            " its pull request until it is merged.",
        ]
        .into_iter()
        .map(|text| Line::styled(surface::fit(text, width + 2), surface::quiet()))
        .collect();
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }
    let selected = selected.min(ships.len() - 1);
    // Each takes two rows: its title, and what it is and does.
    let shown = usize::from(area.height / 2).max(1);
    let first = selected.saturating_sub(shown - 1);
    let mut lines = Vec::new();
    for (index, ship) in ships.iter().enumerate().skip(first).take(shown) {
        let background = selected_background(index == selected);
        let (mark, tone) = state_mark(ship);
        let word = ship.word();
        let title = if ship.title.is_empty() {
            &ship.branch
        } else {
            &ship.title
        };
        let room = width.saturating_sub(display_width(word) + 3);
        let mut row = vec![
            Span::styled(format!(" {mark} "), tone.patch(background)),
            Span::styled(
                surface::fit(&safe_text(title), room),
                surface::foreground().patch(background),
            ),
        ];
        let end = if ship.cards.is_empty() {
            surface::quiet()
        } else {
            surface::accent_plain()
        };
        pad_between(
            &mut row,
            vec![Span::styled(format!("{word} "), end.patch(background))],
            area.width,
        );
        lines.push(Line::from(row).style(background));
        let detail = match &ship.pull_request {
            Some(pull) => format!("   #{} · {}", pull.number, ship.branch),
            None => format!("   {}", ship.branch),
        };
        lines.push(
            Line::styled(
                surface::fit(&safe_text(&detail), width + 2),
                surface::quiet().patch(background),
            )
            .style(background),
        );
        let y = area.y + u16::try_from((index - first) * 2).unwrap_or(u16::MAX);
        hits.push((
            Rect::new(area.x, y, area.width, 2).intersection(area),
            PaneClick::Row(index),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn state_mark(ship: &ShipStatus) -> (&'static str, Style) {
    if !ship.cards.is_empty() {
        return ("?", surface::accent_plain());
    }
    match ship.state {
        ShipState::Merged => ("✓", surface::ok()),
        ShipState::Failed => ("✗", surface::fault()),
        ShipState::Watching if ship.ready => ("✓", surface::ok()),
        ShipState::Reviewing | ShipState::Watching if ship.doing.is_some() => {
            ("▪", running_square_style())
        }
        ShipState::Reviewing | ShipState::Watching => ("⇡", glyph_style()),
        ShipState::Paused | ShipState::Stopped | ShipState::Closed => ("▪", surface::line()),
    }
}

/// Draw one ship into `area`, keeping its scroll inside it.
pub(super) fn render_ship(
    frame: &mut Frame<'_>,
    book: &ShipBook,
    tab: &mut ShipTab,
    area: Rect,
    hits: &mut Vec<(Rect, PaneClick)>,
) {
    let Some(ship) = book.all.get(&tab.id) else {
        frame.render_widget(
            Paragraph::new(Line::styled(" Waiting for Snout…", surface::quiet())),
            area,
        );
        return;
    };
    let mut head = Head::new(ship, tab.view, area);
    let top = u16::try_from(head.lines.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    hits.append(&mut head.hits);
    frame.render_widget(
        Paragraph::new(head.lines),
        Rect::new(area.x, area.y, area.width, top),
    );
    let body = Rect::new(area.x, area.y + top, area.width, area.height - top);
    if body.height == 0 {
        return;
    }
    let mut steps = Steps::new(usize::from(area.width).saturating_sub(2));
    match tab.view {
        ShipView::Steps => steps.write(ship, tab.picked, tab.unfolded),
        ShipView::Log => steps.log(ship),
        ShipView::Diff => steps.diff(book.diff.as_ref().filter(|(id, _)| *id == ship.id)),
    }
    let rows = usize::from(body.height);
    tab.scroll = tab.scroll.min(steps.lines.len().saturating_sub(rows));
    // The picked finding stays on screen.
    if let Some((from, to)) = steps.picked {
        if from < tab.scroll {
            tab.scroll = from;
        } else if to > tab.scroll + rows {
            tab.scroll = to.saturating_sub(rows).min(from);
        }
    }
    for target in steps.targets {
        let Some(row) = target
            .line
            .checked_sub(tab.scroll)
            .filter(|row| *row < rows)
        else {
            continue;
        };
        let cell = |value: usize| u16::try_from(value).unwrap_or(u16::MAX);
        let place = Rect::new(
            body.x.saturating_add(cell(target.x + 1)),
            body.y + cell(row),
            cell(target.width),
            1,
        );
        hits.push((place.intersection(body), target.click));
    }
    let lines: Vec<_> = steps
        .lines
        .into_iter()
        .skip(tab.scroll)
        .take(rows)
        .map(|mut line| {
            line.spans.insert(0, Span::raw(" "));
            line
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), body);
}

/// The rows that stay on top: where the ship is, and its views.
struct Head {
    lines: Vec<Line<'static>>,
    hits: Vec<(Rect, PaneClick)>,
}

impl Head {
    fn new(ship: &ShipStatus, view: ShipView, area: Rect) -> Self {
        let (mark, tone) = state_mark(ship);
        let ended = ship.ended_at.unwrap_or_else(now);
        let word = match ship.state {
            ShipState::Merged => match &ship.merged_by {
                Some(who) => format!("Merged by {}", safe_text(who)),
                None => "Merged".to_owned(),
            },
            _ => {
                let word = ship.word();
                word[..1].to_uppercase() + &word[1..]
            }
        };
        let mut hits = Vec::new();
        let mut views = Vec::new();
        let views_width: usize = ShipView::ALL
            .iter()
            .map(|view| display_width(view.label()) + 2)
            .sum();
        let mut x = usize::from(area.width).saturating_sub(views_width);
        for shown in ShipView::ALL {
            let label = shown.label();
            let style = if shown == view {
                surface::foreground().add_modifier(Modifier::BOLD)
            } else {
                surface::quiet()
            };
            let cells = display_width(label);
            let place = Rect::new(
                area.x + u16::try_from(x).unwrap_or(u16::MAX),
                area.y,
                u16::try_from(cells).unwrap_or(u16::MAX),
                1,
            );
            hits.push((place.intersection(area), PaneClick::ShipView(shown)));
            views.push(Span::styled(label, style));
            views.push(Span::raw("  "));
            x += cells + 2;
        }
        let time = crate::app::status::fmt_elapsed_compact(ended.saturating_sub(ship.started_at));
        let room = usize::from(area.width).saturating_sub(views_width + 4);
        let mut first = vec![
            Span::styled(format!(" {mark} "), tone),
            Span::styled(
                surface::fit(&format!("{word} · {time}"), room),
                surface::foreground(),
            ),
        ];
        pad_between(&mut first, views, area.width);
        let width = usize::from(area.width).saturating_sub(2);
        let route = if ship.base.is_empty() {
            ship.branch.clone()
        } else {
            format!("{} → {}", ship.branch, ship.base)
        };
        let mut lines = vec![
            Line::from(first),
            Line::styled(
                format!(" {}", surface::fit(&safe_text(&route), width)),
                surface::quiet(),
            ),
        ];
        if let Some(doing) = ship.doing.as_ref().filter(|_| ship.state.is_live()) {
            lines.push(Line::from(vec![
                Span::raw(" "),
                Span::styled("▪ ", running_square_style()),
                Span::styled(
                    surface::fit(&safe_text(doing), width.saturating_sub(2)),
                    surface::foreground(),
                ),
            ]));
        }
        lines.push(Line::default());
        Self { lines, hits }
    }
}

struct Steps {
    width: usize,
    lines: Vec<Line<'static>>,
    targets: Vec<DocTarget>,
    /// The rows of the picked finding.
    picked: Option<(usize, usize)>,
}

impl Steps {
    fn new(width: usize) -> Self {
        Self {
            width: width.max(1),
            lines: Vec::new(),
            targets: Vec::new(),
            picked: None,
        }
    }

    fn section(&mut self, title: &str, end: &str) {
        let mut row = vec![Span::styled(title.to_owned(), surface::quiet())];
        let room = self.width.saturating_sub(display_width(title) + 2);
        pad_between(
            &mut row,
            vec![Span::styled(
                surface::fit(&safe_text(end), room),
                surface::quiet(),
            )],
            u16::try_from(self.width).unwrap_or(u16::MAX),
        );
        self.lines.push(Line::from(row));
    }

    fn end_section(&mut self) {
        self.lines.push(Line::default());
    }

    fn wrapped(&mut self, indent: usize, text: &str, style: Style) {
        for row in safe_text(text).lines() {
            for row in wrap_text(row, self.width.saturating_sub(indent).max(1)) {
                self.lines
                    .push(Line::styled(format!("{}{row}", " ".repeat(indent)), style));
            }
        }
    }

    /// `mark text … end`, on one line.
    fn row(&mut self, mark: (&'static str, Style), text: &str, end: &str, background: Style) {
        let end = surface::fit(&safe_text(end), self.width / 2);
        let room = self.width.saturating_sub(display_width(&end) + 4);
        let mut row = vec![
            Span::styled(format!("{} ", mark.0), mark.1.patch(background)),
            Span::styled(
                surface::fit(&safe_text(text), room),
                surface::foreground().patch(background),
            ),
        ];
        pad_between(
            &mut row,
            vec![Span::styled(end, surface::quiet().patch(background))],
            u16::try_from(self.width).unwrap_or(u16::MAX),
        );
        self.lines.push(Line::from(row));
    }

    fn write(&mut self, ship: &ShipStatus, picked: Option<usize>, unfolded: bool) {
        let plain = Style::default();
        for card in &ship.cards {
            self.card(card);
            self.end_section();
        }
        if let Some(error) = &ship.error {
            self.wrapped(0, error, surface::fault());
            self.end_section();
        }
        if let Some(note) = &ship.note {
            self.wrapped(0, note, surface::warning());
            self.end_section();
        }
        if let Some(pull) = &ship.pull_request {
            let kind = if pull.draft { "draft" } else { "" };
            self.section("PULL REQUEST", kind);
            self.targets.push(DocTarget {
                line: self.lines.len(),
                x: 0,
                width: self.width,
                click: PaneClick::Key(KeyCode::Char('o')),
            });
            self.wrapped(
                0,
                &format!("#{} {}", pull.number, ship.title),
                surface::foreground(),
            );
            self.end_section();
        }
        if let Some(reader) = &ship.reader {
            let real = ship
                .findings
                .iter()
                .filter(|finding| finding.state != FindingState::NotReal)
                .count();
            let title = match ship.findings.len() {
                0 => "REVIEW · nothing found".to_owned(),
                found => format!("REVIEW · {found} found · {real} real"),
            };
            let reader = reader.rsplit('/').next().unwrap_or(reader);
            self.section(&title, &format!("read by {reader}"));
            for (index, finding) in ship.findings.iter().enumerate() {
                let (mark, word) = match finding.state {
                    FindingState::Open => (("·", surface::quiet()), "open"),
                    FindingState::Fixed => (("✓", surface::ok()), "fixed"),
                    FindingState::NotReal => (("-", surface::quiet()), "not real"),
                    FindingState::Unsettled => (("?", surface::accent_plain()), "not settled"),
                };
                let chosen = picked == Some(index);
                let from = self.lines.len();
                self.targets.push(DocTarget {
                    line: from,
                    x: 0,
                    width: self.width,
                    click: PaneClick::Finding(index),
                });
                self.row(mark, &finding.place, word, selected_background(chosen));
                if chosen && unfolded {
                    self.wrapped(2, &finding.problem, surface::foreground());
                    if let Some(answer) = &finding.answer {
                        self.wrapped(2, answer, surface::quiet());
                    }
                } else {
                    let problem =
                        surface::fit(&safe_text(&finding.problem), self.width.saturating_sub(2));
                    self.lines
                        .push(Line::styled(format!("  {problem}"), surface::quiet()));
                }
                if chosen {
                    self.picked = Some((from, self.lines.len()));
                }
            }
            self.end_section();
        }
        if !ship.checks.is_empty() {
            let passed = |state| {
                ship.checks
                    .iter()
                    .filter(|check| check.state == state)
                    .count()
            };
            let end = format!("{} of {}", passed(CheckState::Passed), ship.checks.len());
            self.section("CHECKS", &end);
            for check in &ship.checks {
                let (mark, word) = match check.state {
                    CheckState::Running => (("▪", running_square_style()), "running"),
                    CheckState::Passed => (("✓", surface::ok()), "passed"),
                    CheckState::Failed => (("✗", surface::fault()), "failed"),
                    CheckState::Skipped => (("-", surface::quiet()), "skipped"),
                };
                let end = check.note.as_deref().unwrap_or(word);
                self.row(mark, &check.name, end, plain);
            }
            self.end_section();
        }
        if !ship.remarks.is_empty() {
            self.section("REVIEWERS", "");
            for remark in &ship.remarks {
                let (mark, word) = match remark.state {
                    RemarkState::Approved => (("✓", surface::ok()), "approved"),
                    RemarkState::ChangesAsked => {
                        (("·", surface::accent_plain()), "asked for changes")
                    }
                    RemarkState::Open => (("?", surface::accent_plain()), "open"),
                    RemarkState::Answered => (("✓", surface::ok()), "answered"),
                    RemarkState::Yours => (("·", surface::accent_plain()), "yours to answer"),
                    RemarkState::Outside => (("-", surface::quiet()), "from outside · left"),
                };
                self.row(mark, &remark.who, word, plain);
                let said = |text: &str| {
                    let first = text.lines().find(|line| !line.trim().is_empty());
                    safe_text(first.unwrap_or_default())
                };
                let room = self.width.saturating_sub(4);
                if !remark.text.trim().is_empty() {
                    let text = surface::fit(&said(&remark.text), room);
                    self.lines
                        .push(Line::styled(format!("  {text}"), surface::quiet()));
                }
                if let Some(answer) = &remark.answer {
                    let text = surface::fit(&said(answer), room.saturating_sub(2));
                    self.lines
                        .push(Line::styled(format!("  ↳ {text}"), surface::foreground()));
                }
            }
            self.end_section();
        }
        if !ship.commits.is_empty() {
            self.section("COMMITS", &ship.commits.len().to_string());
            for commit in &ship.commits {
                let room = self.width.saturating_sub(9);
                self.lines.push(Line::from(vec![
                    Span::styled(format!("{}  ", safe_text(commit.short())), glyph_style()),
                    Span::styled(
                        surface::fit(&safe_text(&commit.subject), room),
                        surface::foreground(),
                    ),
                ]));
            }
            self.end_section();
        }
        if ship.cost.micros > 0 {
            let more = if ship.cost.unpriced { " or more" } else { "" };
            self.lines.push(Line::styled(
                format!("{}{more} spent on this ship", dollars(ship.cost.micros)),
                surface::quiet(),
            ));
        }
    }

    fn card(&mut self, card: &ShipCard) {
        let card = RunCard {
            id: card.id,
            task: None,
            title: card.title.clone(),
            detail: card.detail.clone(),
            choices: card.choices.clone(),
        };
        super::run_view::card_lines(&mut self.lines, &mut self.targets, &card, self.width);
    }

    fn log(&mut self, ship: &ShipStatus) {
        if ship.log.is_empty() {
            self.wrapped(0, "Nothing yet", surface::quiet());
        }
        for entry in &ship.log {
            let at =
                crate::app::status::fmt_elapsed_compact(entry.at.saturating_sub(ship.started_at));
            self.wrapped(0, &format!("after {at}"), surface::quiet());
            self.wrapped(2, &entry.text, surface::foreground());
        }
    }

    fn diff(&mut self, diff: Option<&(String, Result<String, String>)>) {
        match diff {
            None => self.wrapped(0, "Reading the diff…", surface::quiet()),
            Some((_, Err(error))) => self.wrapped(0, error, surface::fault()),
            Some((_, Ok(text))) if text.trim().is_empty() => {
                self.wrapped(0, "No difference from its base", surface::quiet());
            }
            Some((_, Ok(text))) => {
                let width = self.width;
                self.lines.extend(text.lines().map(|line| {
                    let text = surface::fit(&safe_text(line), width);
                    Line::styled(text, surface::diff_line(line))
                }));
            }
        }
    }
}

fn now() -> u64 {
    super::run_view::now_ms() / 1000
}
