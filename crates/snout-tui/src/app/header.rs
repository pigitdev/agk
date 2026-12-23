use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::layout::Header;
use super::status::{activity_dot, fmt_elapsed_compact, summary_shimmer};
use super::status_line::permission_meaning;
use super::{App, MenuClick};
use crate::mark;
use crate::surface;
use crate::text::{safe_text, width::display_width};
use crate::ui::{keys::Keys, number::compact, section::pad_between, table};

/// The checked-out branch of the workspace's git repository, read once from
/// `.git/HEAD`. A detached head shows its short commit.
pub(super) fn branch(workspace: &Path) -> Option<String> {
    let dot_git = workspace.join(".git");
    let git_dir = if dot_git.is_file() {
        let pointer = fs::read_to_string(&dot_git).ok()?;
        let target = PathBuf::from(pointer.strip_prefix("gitdir:")?.trim());
        if target.is_absolute() {
            target
        } else {
            workspace.join(target)
        }
    } else {
        dot_git
    };
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    let name = match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_owned(),
        None if head.len() >= 7 && head.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            head[..7].to_owned()
        }
        None => return None,
    };
    let name = safe_text(&name);
    (!name.is_empty() && name.len() <= 128).then_some(name)
}

/// The workspace path with the home directory written as `~`.
fn home_relative(path: &Path, home: Option<&Path>) -> String {
    let text = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    };
    safe_text(&text).replace(['\n', '\t'], " ")
}

/// The workspace as the header shows it, worked out once at startup.
pub(super) fn workspace_label(workspace: &Path) -> String {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    home_relative(workspace, home.as_deref())
}

fn place(app: &App<'_>, width: usize) -> Vec<Span<'static>> {
    place_spans(&app.workspace_label, app.branch.as_deref(), width)
}

/// The workspace and its git branch in `width` cells. The path gives up
/// its start first, so the folder Snout works in stays readable.
pub(super) fn place_spans(path: &str, branch: Option<&str>, width: usize) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let branch_width = branch.map_or(0, |branch| display_width(branch) + 3);
    spans.push(Span::styled(
        surface::fit_start(path, width.saturating_sub(branch_width)),
        surface::quiet(),
    ));
    if let Some(branch) = branch {
        spans.push(Span::styled(" · ", surface::quiet()));
        spans.push(Span::styled(
            surface::fit(branch, width.saturating_sub(3)),
            surface::foreground(),
        ));
    }
    spans
}

pub(super) fn render(frame: &mut Frame<'_>, app: &App<'_>, area: Rect, header: Header) {
    if area.is_empty() {
        return;
    }
    if header == Header::Welcome {
        welcome_head(frame, app, area);
    }
}

/// A user message on one line, for the top of the transcript: line breaks
/// become spaces, and what does not fit ends in an ellipsis.
pub(super) fn pinned_prompt(prompt: &str, width: u16) -> Line<'static> {
    let text = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let width = usize::from(width);
    let mut spans = vec![
        Span::styled("› ", surface::quiet().add_modifier(Modifier::BOLD)),
        Span::raw(surface::fit(&text, width.saturating_sub(3))),
    ];
    let used: usize = spans.iter().map(Span::width).sum();
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    Line::from(spans).style(surface::prompt_style(true))
}

/// The mark beside the version, the workspace, and what the
/// permission mode means.
fn welcome_head(frame: &mut Frame<'_>, app: &App<'_>, area: Rect) {
    let indent = 2;
    let text_x = usize::from(indent + mark::WIDTH + 3);
    let room = usize::from(area.width).saturating_sub(text_x + 1);
    let version = env!("CARGO_PKG_VERSION");
    let meaning = app
        .client
        .as_ref()
        .map(|client| {
            let (label, _) =
                super::status_line::permission(client).unwrap_or(("", surface::Tone::Muted));
            let meaning = permission_meaning(client);
            match label {
                "" => String::new(),
                "AUTO" => format!("Auto mode: {meaning}."),
                "ASK" => format!("Ask mode: {meaning}."),
                _ => {
                    let mut text = meaning.to_owned();
                    if let Some(first) = text.get_mut(..1) {
                        first.make_ascii_uppercase();
                    }
                    format!("{text}.")
                }
            }
        })
        .unwrap_or_default();
    // Three lines beside the middle of the mark's five rows.
    let details: [Vec<Span<'static>>; mark::HEIGHT as usize] = [
        Vec::new(),
        vec![
            Span::styled("Snout", surface::foreground().add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {version}"), surface::quiet()),
        ],
        place(app, room),
        vec![Span::styled(surface::fit(&meaning, room), surface::quiet())],
        Vec::new(),
    ];
    let mut lines = vec![Line::default()];
    for (row, detail) in mark::rows().into_iter().zip(details) {
        let mut spans = vec![Span::raw(" ".repeat(usize::from(indent)))];
        spans.extend(row);
        spans.push(Span::raw("   "));
        spans.extend(detail);
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// Recent sessions and one tip, under the welcome head.
pub(super) fn welcome(frame: &mut Frame<'_>, app: &mut App<'_>, area: Rect) {
    const TIPS: [&str; 5] = [
        "Type @ to put a workspace file in your prompt.",
        "Type / to see every command.",
        "Shift+Tab changes what Snout may do without asking.",
        "/model switches models; /accounts adds a provider.",
        "/usage shows context, tokens and cost.",
    ];
    let current = app
        .client
        .as_ref()
        .map_or("", |client| client.session.as_str())
        .to_owned();
    let fresh_draft = app.composer.text().is_empty() && !app.has_attachments();
    let width = area.width.saturating_sub(4);
    let mut rows = Vec::new();
    let sessions: Vec<_> = app.welcome_sessions.recent(&current).cloned().collect();
    if !sessions.is_empty() && area.height >= 5 {
        let mut heading = vec![Span::styled(
            "Recent sessions",
            surface::foreground().add_modifier(Modifier::BOLD),
        )];
        if fresh_draft {
            heading.push(Span::raw("   "));
            heading.extend(Keys::new(&[("↓", "select"), ("⏎", "resume")]).line().spans);
        }
        rows.push(Line::from(heading));
        let title_cells = usize::from(width).saturating_sub(30).clamp(12, 48);
        for (index, session) in sessions
            .iter()
            .take(usize::from(area.height.saturating_sub(5)).min(6))
            .enumerate()
        {
            let selected = fresh_draft && app.welcome_sessions.picker.selected == index;
            if fresh_draft {
                app.menu_hits.push((
                    Rect::new(area.x, area.y + rows.len() as u16, area.width, 1),
                    MenuClick::Welcome(index),
                ));
            }
            let title = safe_text(session.title.as_deref().unwrap_or(&session.id));
            let model = safe_text(super::status_line::model_alias(&session.model));
            let age = session.age().unwrap_or_default();
            let spans = vec![
                Span::styled(table::cell(&title, title_cells), surface::foreground()),
                Span::raw("  "),
                Span::styled(table::cell(&model, 18), surface::quiet()),
                Span::raw("  "),
                Span::styled(age, surface::quiet()),
            ];
            rows.push(table::choice(spans, selected, width + 2));
        }
        rows.push(Line::default());
    }
    rows.push(Line::from(vec![
        Span::styled("  Tip  ", surface::quiet()),
        Span::styled(
            surface::fit(
                TIPS[app.welcome_tip % TIPS.len()],
                usize::from(width).saturating_sub(5),
            ),
            surface::foreground(),
        ),
    ]));
    let lines: Vec<Line<'static>> = rows
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

/// The turn strip above the composer: what the model is doing, for how long,
/// and the tokens this turn has moved.
pub(super) fn turn_strip(app: &App<'_>, width: u16, started: Instant) -> Line<'static> {
    let (label, phase) = app.summary.label().unwrap_or(("Working", started));
    let turn_time = started.elapsed();
    let elapsed = fmt_elapsed_compact(turn_time.as_secs());
    let (sent, received) = app.turn_tokens();
    let mut facts = vec![Span::styled(format!("   {elapsed}"), surface::quiet())];
    if (sent > 0 || received > 0) && width >= 56 {
        facts.push(Span::styled(
            format!("   ↑ {}  ↓ {}", compact(sent), compact(received)),
            surface::quiet(),
        ));
    }
    let interrupt = if width >= 44 {
        Keys::new(&[("esc", "interrupt")]).line().spans
    } else {
        Vec::new()
    };
    let fixed: usize = facts
        .iter()
        .chain(&interrupt)
        .map(Span::width)
        .sum::<usize>()
        + 4;
    let label = surface::fit(label, usize::from(width).saturating_sub(fixed));
    let mut spans = vec![Span::raw(" "), activity_dot(turn_time)];
    spans.extend(summary_shimmer(&label, phase.elapsed()));
    spans.extend(facts);
    if !interrupt.is_empty() {
        let mut right = interrupt;
        right.push(Span::raw(" "));
        pad_between(&mut spans, right, width);
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_reads_the_head_of_a_repository_or_worktree() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(branch(root.path()), None);
        let git = root.path().join(".git");
        fs::create_dir(&git).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(branch(root.path()).as_deref(), Some("main"));
        fs::write(
            git.join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(branch(root.path()).as_deref(), Some("0123456"));

        let worktree = tempfile::tempdir().unwrap();
        fs::write(
            worktree.path().join(".git"),
            format!("gitdir: {}\n", git.display()),
        )
        .unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        assert_eq!(branch(worktree.path()).as_deref(), Some("feature/x"));
        fs::write(git.join("HEAD"), "garbage").unwrap();
        assert_eq!(branch(root.path()), None);
    }

    #[test]
    fn a_pinned_message_is_one_line_cut_to_the_width() {
        let line = pinned_prompt("fix the\nbuild   please, then run every test", 24);
        assert_eq!(line.width(), 24);
        assert_eq!(line.to_string().trim_end(), "› fix the build please…");
        assert_eq!(pinned_prompt("short", 24).to_string().trim_end(), "› short");
    }

    #[test]
    fn a_branch_stays_whole_while_the_path_gives_up_its_start() {
        let text = |width| {
            place_spans("~/RustProjects/snout", Some("main"), width)
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };
        assert_eq!(text(40), "~/RustProjects/snout · main");
        assert_eq!(text(14), "…/snout · main");
    }

    #[test]
    fn paths_under_home_start_with_a_tilde() {
        let home = Path::new("/home/someone");
        assert_eq!(
            home_relative(Path::new("/home/someone/RustProjects/snout"), Some(home)),
            "~/RustProjects/snout"
        );
        assert_eq!(home_relative(home, Some(home)), "~");
        assert_eq!(
            home_relative(Path::new("/srv/snout"), Some(home)),
            "/srv/snout"
        );
        assert_eq!(home_relative(Path::new("/srv/snout"), None), "/srv/snout");
    }
}
