use super::search::Query;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BuiltIn {
    Accounts,
    Permissions,
    Effort,
    Usage,
    New,
    Clear,
    Resume,
    Rename,
    Fork,
    Compact,
    Queue,
    Help,
    Quit,
    Diff,
    Model,
    Skills,
    Mcp,
    Attach,
    Mention,
    Status,
    Statusline,
    Theme,
    Copy,
    Export,
    Pwd,
}

impl BuiltIn {
    const ALL: [Self; 25] = [
        Self::Accounts,
        Self::Permissions,
        Self::Effort,
        Self::Usage,
        Self::New,
        Self::Clear,
        Self::Resume,
        Self::Rename,
        Self::Fork,
        Self::Compact,
        Self::Queue,
        Self::Help,
        Self::Quit,
        Self::Diff,
        Self::Model,
        Self::Skills,
        Self::Mcp,
        Self::Attach,
        Self::Mention,
        Self::Status,
        Self::Statusline,
        Self::Theme,
        Self::Copy,
        Self::Export,
        Self::Pwd,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Accounts => "/accounts",
            Self::Permissions => "/permissions",
            Self::Effort => "/effort",
            Self::Usage => "/usage",
            Self::New => "/new",
            Self::Clear => "/clear",
            Self::Resume => "/resume",
            Self::Rename => "/rename",
            Self::Fork => "/fork",
            Self::Compact => "/compact",
            Self::Queue => "/queue",
            Self::Help => "/help",
            Self::Quit => "/quit",
            Self::Diff => "/diff",
            Self::Model => "/model",
            Self::Skills => "/skills",
            Self::Mcp => "/mcp",
            Self::Attach => "/attach",
            Self::Mention => "/mention",
            Self::Status => "/status",
            Self::Statusline => "/statusline",
            Self::Theme => "/theme",
            Self::Copy => "/copy",
            Self::Export => "/export",
            Self::Pwd => "/pwd",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Accounts => "Switch model or enter an API key",
            Self::Permissions => "Choose a permission mode",
            Self::Effort => "Set model reasoning effort",
            Self::Usage => "View token use and estimated cost",
            Self::New => "Start a fresh session",
            Self::Clear => "Clear the terminal and start a fresh session",
            Self::Resume => "Open a session by ID",
            Self::Rename => "Name the current session",
            Self::Fork => "Branch the current conversation into a new session",
            Self::Compact => "Summarize older context and keep recent turns",
            Self::Queue => "Manage queued follow-ups",
            Self::Help => "Show keyboard shortcuts",
            Self::Quit => "Exit the terminal UI",
            Self::Diff => "Inspect file changes captured in this session",
            Self::Model => "Choose the model for this session",
            Self::Skills => "Browse available skills and add one to your prompt",
            Self::Mcp => "Browse MCP tools available to this session",
            Self::Attach => "Add or remove a workspace image",
            Self::Mention => "Include a workspace file in the next prompt",
            Self::Status => "Show the active session and context",
            Self::Statusline => "Configure the terminal status line",
            Self::Theme => "Preview and choose a terminal theme",
            Self::Copy => "Copy the latest response or a code block",
            Self::Export => "Save the conversation as Markdown",
            Self::Pwd => "Show the current workspace directory",
        }
    }

    pub fn runs_while_waiting(self) -> bool {
        matches!(
            self,
            Self::Usage
                | Self::Help
                | Self::Diff
                | Self::Quit
                | Self::Queue
                | Self::Status
                | Self::Statusline
                | Self::Theme
                | Self::Mention
                | Self::Copy
                | Self::Pwd
        )
    }

    fn alias(self) -> &'static str {
        match self {
            Self::Model => "/models",
            Self::Permissions => "/mode",
            Self::Quit => "/exit",
            Self::Pwd => "/cwd",
            command => command.name(),
        }
    }

    pub fn accepts_args(self) -> bool {
        matches!(
            self,
            Self::Resume
                | Self::Attach
                | Self::Rename
                | Self::Fork
                | Self::New
                | Self::Clear
                | Self::Export
                | Self::Statusline
                | Self::Theme
                | Self::Mention
        )
    }

    pub fn parse(input: &str) -> Option<(Self, &str)> {
        let text = input.trim();
        let (name, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        Self::ALL
            .into_iter()
            .find(|command| name == command.name() || name == command.alias())
            .map(|command| (command, args.trim()))
    }

    pub fn matching(input: &str, search_description: bool) -> Vec<Self> {
        let input = input.trim().to_ascii_lowercase();
        let query = input.strip_prefix('/').unwrap_or(&input);
        let mut matches: Vec<_> = Self::ALL
            .into_iter()
            .filter_map(|command| Some((command.match_rank(query, search_description)?, command)))
            .collect();
        matches.sort_by_key(|&(rank, _)| rank);
        if !matches.is_empty() {
            return matches.into_iter().map(|(_, command)| command).collect();
        }
        let query = Query::new(query);
        let mut fuzzy: Vec<_> = Self::ALL
            .into_iter()
            .filter_map(|command| {
                let primary = [(command.name(), 400), (command.alias(), 200)];
                let fields = [primary[0], primary[1], (command.description(), 0)];
                let fields = if search_description {
                    &fields[..]
                } else {
                    &primary[..]
                };
                Some((query.score(fields)?, command))
            })
            .collect();
        fuzzy.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        fuzzy.into_iter().map(|(_, command)| command).collect()
    }

    fn match_rank(self, query: &str, search_description: bool) -> Option<u8> {
        let name = &self.name()[1..];
        let alias = &self.alias()[1..];
        if query.is_empty() || name == query {
            Some(0)
        } else if alias == query {
            Some(1)
        } else if name.starts_with(query) {
            Some(2)
        } else if alias.starts_with(query) {
            Some(3)
        } else if search_description && (name.contains(query) || alias.contains(query)) {
            Some(4)
        } else if search_description && self.description().to_ascii_lowercase().contains(query) {
            Some(5)
        } else {
            None
        }
    }
}

pub(super) fn slash_query(draft: &str) -> bool {
    draft.strip_prefix('/').is_some_and(|query| {
        query
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    })
}

pub(super) fn edit_line(text: &mut String, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Backspace => {
            text.pop();
            true
        }
        KeyCode::Char(ch)
            if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                && !ch.is_control()
                && text.len() + ch.len_utf8() <= 256 =>
        {
            text.push(ch);
            true
        }
        _ => false,
    }
}

pub(super) fn paste_line(text: &mut String, input: &str) {
    for ch in input.trim().chars().take_while(|ch| !ch.is_control()) {
        if text.len() + ch.len_utf8() > 256 {
            break;
        }
        text.push(ch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_commands_are_prefixes_and_palette_can_search_descriptions() {
        assert!(slash_query("/a"));
        assert!(!slash_query("/tmp/file"));
        assert!(!slash_query("/resume t-id"));
        assert!(BuiltIn::matching("/a", false) == vec![BuiltIn::Accounts, BuiltIn::Attach]);
        assert!(BuiltIn::matching("/ac", false) == vec![BuiltIn::Accounts]);
        assert!(BuiltIn::matching("api key", true) == vec![BuiltIn::Accounts]);
        assert!(BuiltIn::parse("/resume\t t-example") == Some((BuiltIn::Resume, "t-example")));
    }

    #[test]
    fn model_menu_is_discoverable_and_separate_from_accounts() {
        assert!(BuiltIn::matching("/model", false) == vec![BuiltIn::Model]);
        assert!(BuiltIn::matching("choose the model", true) == vec![BuiltIn::Model]);
        assert!(BuiltIn::parse("/models") == Some((BuiltIn::Model, "")));
        assert!(BuiltIn::parse("/accounts") == Some((BuiltIn::Accounts, "")));
    }

    #[test]
    fn a_command_prefix_beats_an_alias_prefix_and_a_description() {
        assert!(BuiltIn::matching("/mo", false) == vec![BuiltIn::Model, BuiltIn::Permissions]);
        assert!(BuiltIn::matching("model", true).first() == Some(&BuiltIn::Model));
        assert!(BuiltIn::matching("/mode", false).first() == Some(&BuiltIn::Permissions));
        assert!(BuiltIn::matching("/ex", false) == vec![BuiltIn::Export, BuiltIn::Quit]);
    }
}
