use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line, Span};

use crate::surface;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Action {
    Send,
    Queue,
    Newline,
    Editor,
    KillStart,
    KillEnd,
    Yank,
    Undo,
    WordBack,
    WordForward,
    Palette,
    PageUp,
    PageDown,
    First,
    Latest,
    Calls,
    Transcript,
    CopyReply,
    CopySelection,
    Retry,
    Permissions,
    TogglePane,
    Interrupt,
    Quit,
    #[cfg(unix)]
    Suspend,
}

struct Binding {
    group: &'static str,
    action: Action,
    label: &'static str,
    description: &'static str,
    keys: &'static [(KeyCode, KeyModifiers)],
}

use Action::*;
use KeyCode::{BackTab, Char, End, Enter, Esc, F, Home, Tab};
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL_SHIFT: KeyModifiers = CTRL.union(SHIFT);

const fn key(
    group: &'static str,
    action: Action,
    label: &'static str,
    description: &'static str,
    keys: &'static [(KeyCode, KeyModifiers)],
) -> Binding {
    Binding {
        group,
        action,
        label,
        description,
        keys,
    }
}

const BINDINGS: &[Binding] = &[
    key(
        "Composer",
        Send,
        "Enter",
        "Send a prompt or steer a running turn",
        &[(Enter, NONE)],
    ),
    key(
        "Composer",
        Queue,
        "Tab",
        "Queue a follow-up during a turn",
        &[(Tab, NONE)],
    ),
    key(
        "Composer",
        Newline,
        "Alt/Shift+Enter",
        "Insert a newline",
        &[(Enter, ALT), (Enter, SHIFT), (Enter, ALT.union(SHIFT))],
    ),
    key(
        "Composer",
        Editor,
        "Ctrl+G",
        "Edit the draft with $VISUAL or $EDITOR",
        &[(Char('g'), CTRL)],
    ),
    key(
        "Composer",
        KillStart,
        "Ctrl+U",
        "Cut to the start of the line",
        &[(Char('u'), CTRL)],
    ),
    key(
        "Composer",
        KillEnd,
        "Ctrl+K",
        "Cut to the end of the line",
        &[(Char('k'), CTRL)],
    ),
    key(
        "Composer",
        Yank,
        "Ctrl+Y",
        "Insert the most recently cut text",
        &[(Char('y'), CTRL)],
    ),
    key(
        "Composer",
        Undo,
        "Ctrl+_",
        "Undo the last edit",
        // Terminals without the kitty keyboard protocol send Ctrl+_ and
        // Ctrl+/ as the same byte, which arrives as Ctrl+7: it undoes while
        // the plan pane is closed and switches panes while it is open.
        &[
            (Char('_'), CTRL),
            (Char('_'), CTRL_SHIFT),
            (Char('7'), CTRL),
        ],
    ),
    key(
        "Composer",
        WordBack,
        "Alt+B",
        "Move back one word",
        &[(Char('b'), ALT)],
    ),
    key(
        "Composer",
        WordForward,
        "Alt+F",
        "Move forward one word",
        &[(Char('f'), ALT)],
    ),
    key(
        "Composer",
        Palette,
        "Ctrl+P",
        "Open the command palette",
        &[(Char('p'), CTRL)],
    ),
    key(
        "Transcript",
        PageUp,
        "PgUp",
        "Scroll up one page",
        &[(KeyCode::PageUp, NONE)],
    ),
    key(
        "Transcript",
        PageDown,
        "PgDn",
        "Scroll down one page",
        &[(KeyCode::PageDown, NONE)],
    ),
    key(
        "Transcript",
        First,
        "Ctrl+Home",
        "Show the first visible transcript entry",
        &[(Home, CTRL)],
    ),
    key(
        "Transcript",
        Latest,
        "Ctrl+End",
        "Jump to the latest output and follow updates",
        &[(End, CTRL)],
    ),
    key(
        "Transcript",
        Calls,
        "F4",
        "Focus tool calls and use Enter to toggle details",
        &[(F(4), NONE)],
    ),
    key(
        "Transcript",
        Transcript,
        "Ctrl+T",
        "Open the detailed transcript",
        &[(Char('t'), CTRL)],
    ),
    key(
        "Transcript",
        CopyReply,
        "Ctrl+O",
        "Copy the latest reply",
        &[(Char('o'), CTRL)],
    ),
    key(
        "Transcript",
        CopySelection,
        "Ctrl+Shift+C",
        "Copy the text selected with the mouse; Ctrl+C does too",
        &[(Char('c'), CTRL_SHIFT), (Char('C'), CTRL_SHIFT)],
    ),
    key(
        "Session",
        Permissions,
        "Shift+Tab",
        "Cycle permission modes",
        &[(BackTab, NONE), (BackTab, SHIFT), (Tab, SHIFT)],
    ),
    key(
        "Session",
        TogglePane,
        "Ctrl+/",
        "Switch focus between the conversation and the plan pane",
        &[
            (Char('/'), CTRL),
            (Char('/'), CTRL_SHIFT),
            (Char('7'), CTRL),
        ],
    ),
    key(
        "Session",
        Retry,
        "Ctrl+R",
        "Retry the last failed prompt from an empty composer",
        &[(Char('r'), CTRL)],
    ),
    key(
        "Session",
        Interrupt,
        "Esc",
        "Interrupt a running turn",
        &[(Esc, NONE)],
    ),
    key(
        "Session",
        Quit,
        "Ctrl+C",
        "Interrupt a turn, or press twice to exit",
        &[(Char('c'), CTRL), (Char('C'), CTRL)],
    ),
    #[cfg(unix)]
    key(
        "Session",
        Suspend,
        "Ctrl+Z",
        "Suspend Snout and return to the shell",
        &[(Char('z'), CTRL)],
    ),
];

impl Action {
    pub(crate) fn matches(self, event: KeyEvent) -> bool {
        BINDINGS.iter().any(|binding| {
            binding.action == self && binding.keys.contains(&(event.code, event.modifiers))
        })
    }

    pub(crate) fn hint(self, description: &str) -> String {
        let label = BINDINGS
            .iter()
            .find(|binding| binding.action == self)
            .map_or("", |binding| binding.label);
        format!("{label} {description}")
    }
}

pub(crate) fn help_lines() -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut group = "";
    for binding in BINDINGS {
        if group != binding.group {
            if !group.is_empty() {
                lines.push(Line::default());
            }
            group = binding.group;
            lines.push(Line::styled(group, surface::accent()));
        }
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<17}", binding.label), surface::accent()),
            Span::raw(binding.description),
        ]));
    }
    lines
}
