use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BuiltIn {
    Accounts,
    Permissions,
    Effort,
    Usage,
    New,
    Resume,
    Help,
    Quit,
    Diff,
    Model,
    Skills,
    Mcp,
    Attach,
}

impl BuiltIn {
    const ALL: [Self; 13] = [
        Self::Accounts,
        Self::Permissions,
        Self::Effort,
        Self::Usage,
        Self::New,
        Self::Resume,
        Self::Help,
        Self::Quit,
        Self::Diff,
        Self::Model,
        Self::Skills,
        Self::Mcp,
        Self::Attach,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Accounts => "/accounts",
            Self::Permissions => "/permissions",
            Self::Effort => "/effort",
            Self::Usage => "/usage",
            Self::New => "/new",
            Self::Resume => "/resume",
            Self::Help => "/help",
            Self::Quit => "/quit",
            Self::Diff => "/diff",
            Self::Model => "/model",
            Self::Skills => "/skills",
            Self::Mcp => "/mcp",
            Self::Attach => "/attach",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Accounts => "Switch model or enter an API key",
            Self::Permissions => "Choose a permission mode",
            Self::Effort => "Set model reasoning effort",
            Self::Usage => "View token use and estimated cost",
            Self::New => "Start a fresh session",
            Self::Resume => "Open a session by ID",
            Self::Help => "Show keyboard shortcuts",
            Self::Quit => "Exit the terminal UI",
            Self::Diff => "Inspect file changes captured in this session",
            Self::Model => "Choose the model for this session",
            Self::Skills => "Browse available skills and add one to your prompt",
            Self::Mcp => "Browse MCP tools available to this session",
            Self::Attach => "Add or remove a workspace image",
        }
    }

    fn alias(self) -> &'static str {
        match self {
            Self::Model => "/models",
            Self::Permissions => "/mode",
            Self::Quit => "/exit",
            command => command.name(),
        }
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
        Self::ALL
            .into_iter()
            .filter(|command| {
                command.name()[1..].starts_with(query)
                    || command.alias()[1..].starts_with(query)
                    || (search_description
                        && command.description().to_ascii_lowercase().contains(query))
            })
            .collect()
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
}
