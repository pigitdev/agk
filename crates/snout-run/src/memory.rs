//! An answer to [`Workspaces`] kept in memory, for tests: a line is a list
//! of changes, each a map from path to contents, and a try's folder is a
//! real folder an agent can write in. It records every call it receives.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result, bail};
use futures::future::BoxFuture;
use snout::server::{ToolCall, ToolDecision, ToolEnded};

use crate::workspaces::{
    Attempt, Completed, DirectAttempt, DirectSave, DirectWorkspaces, History, HostRecord, Keep,
    Landed, Line, LineStart, Workspace, Workspaces,
};

/// Files by path, relative to a folder's root, `/` between parts.
type Files = BTreeMap<String, String>;

/// What a change does to each path it names: its new contents, or `None`
/// when it removes the file.
type Change = BTreeMap<String, Option<String>>;

/// Files under this folder are never part of a line's work.
const OWN: &str = ".agenkitty";

/// A call the answer received, in the order received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    Begin {
        name: String,
    },
    Adopt {
        name: String,
    },
    Checkout,
    History,
    KeepFix,
    End,
    Open(Attempt),
    Find(Attempt),
    Complete(Attempt),
    Land(Vec<Attempt>),
    SetAside(Attempt),
    Close(Attempt, Keep),
    /// A tool was about to run in a try's folder.
    BeforeTool {
        attempt: Attempt,
        tool: String,
    },
    /// A batch of tool calls ended in a try's folder: each call's tool.
    ToolsEnded {
        attempt: Attempt,
        tools: Vec<String>,
    },
    Changed(Attempt),
    Show(String, PathBuf),
    TurnContext(Attempt),
    /// The run started with these records of earlier starts.
    Recover(Vec<HostRecord>),
}

/// Lines as lists of changes in memory, with their folders under one root.
pub struct MemoryWorkspaces {
    root: PathBuf,
    state: Mutex<State>,
    /// Tools to block, with the reason the agent is told.
    blocked: HashMap<String, String>,
    /// Text for the head of every try's prompt.
    context: Option<String>,
    /// Write an `opened` record in the run's log for each try opened.
    journal: bool,
    #[cfg(test)]
    pub(crate) saved: Vec<(crate::Working, String)>,
}

#[derive(Default)]
struct State {
    lines: HashMap<String, LineState>,
    /// Lines that exist before any run, to adopt: each starts from the files
    /// of the workspace that first adopts it.
    existing: HashSet<String>,
    calls: Vec<Call>,
    /// The last change id given out.
    last: u64,
}

struct LineState {
    /// The files the line started from.
    base: Files,
    /// What landed on it, oldest first: an id, a message, the change.
    landed: Vec<(String, String, Change)>,
    /// The try under way for each task.
    tries: HashMap<u32, Try>,
    direct: HashMap<DirectAttempt, Try>,
    installed: HashSet<DirectAttempt>,
    published: HashMap<DirectAttempt, Option<String>>,
    /// Tries set aside, by their names.
    aside: HashMap<String, Change>,
    /// The kept work of tries closed with it, by task.
    closed: HashMap<u32, Change>,
}

struct Try {
    folder: PathBuf,
    /// The line's files when the try opened.
    start: Files,
    /// Its files when its turn last ended.
    last: Files,
}

impl LineState {
    fn files(&self) -> Files {
        let mut files = self.base.clone();
        for (_, _, change) in &self.landed {
            apply(&mut files, change);
        }
        files
    }
}

impl MemoryWorkspaces {
    /// Lines' folders go under `root`, which is made when missing.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            state: Mutex::new(State::default()),
            blocked: HashMap::new(),
            context: None,
            journal: false,
            #[cfg(test)]
            saved: Vec::new(),
        }
    }

    /// Write an `opened` record, with the task and the try's number, in the
    /// run's log each time a try is opened.
    #[must_use]
    pub fn journaling(mut self) -> Self {
        self.journal = true;
        self
    }

    /// Block every call of `tool` in a try's folder, telling the agent
    /// `reason`.
    #[must_use]
    pub fn blocking(mut self, tool: impl Into<String>, reason: impl Into<String>) -> Self {
        self.blocked.insert(tool.into(), reason.into());
        self
    }

    /// Put `context` at the head of every try's prompt.
    #[must_use]
    pub fn with_turn_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// A line named `name` exists before any run begins it, so a run can
    /// adopt it. It holds the files of the workspace that first adopts it.
    #[must_use]
    pub fn with_existing_line(self, name: impl Into<String>) -> Self {
        self.state().existing.insert(name.into());
        self
    }

    /// Every call received so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.state().calls.clone()
    }

    /// The contents of `path` in the work set aside under `name`, or kept
    /// when task `task`'s try was closed with its work.
    pub fn kept(&self, line: &Line, name: Option<&str>, task: u32, path: &str) -> Option<String> {
        let state = self.state();
        let line = state.lines.get(&line.name)?;
        let change = match name {
            Some(name) => line.aside.get(name)?,
            None => line.closed.get(&task)?,
        };
        change.get(path).cloned().flatten()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, call: Call) {
        self.state().calls.push(call);
    }

    fn line_tree(line: &Line) -> PathBuf {
        line.folder.join("plan")
    }

    fn try_tree(line: &Line, attempt: Attempt) -> PathBuf {
        match attempt.agent {
            Some(agent) => line.folder.join(format!("a{agent}")),
            None => line.folder.join(format!("t{}", attempt.task)),
        }
    }
}

impl Workspaces for MemoryWorkspaces {
    fn direct(&self) -> Option<&dyn DirectWorkspaces> {
        Some(self)
    }
    fn begin<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>> {
        Box::pin(async move {
            self.record(Call::Begin {
                name: start.name.clone(),
            });
            let folder = self.root.join(&start.key);
            let mut state = self.state();
            if state.lines.contains_key(&start.name) {
                bail!("The line {} already exists", start.name);
            }
            if folder.exists() {
                bail!("{} is left from an earlier run", folder.display());
            }
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("Could not create {}", folder.display()))?;
            state.lines.insert(
                start.name.clone(),
                LineState {
                    base: read(&start.workspace)?,
                    landed: Vec::new(),
                    tries: HashMap::new(),
                    direct: HashMap::new(),
                    installed: HashSet::new(),
                    published: HashMap::new(),
                    aside: HashMap::new(),
                    closed: HashMap::new(),
                },
            );
            Ok(Line {
                workspace: start.workspace.clone(),
                name: start.name.clone(),
                base: start.base.clone().unwrap_or_else(|| "base".to_owned()),
                folder,
                log: start.log.clone(),
            })
        })
    }

    fn adopt<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>> {
        Box::pin(async move {
            self.record(Call::Adopt {
                name: start.name.clone(),
            });
            let folder = self.root.join(&start.key);
            let mut state = self.state();
            if !state.lines.contains_key(&start.name) {
                if !state.existing.remove(&start.name) {
                    bail!(
                        "The line {} doesn't exist, so there is nothing to adopt",
                        start.name
                    );
                }
                state.lines.insert(
                    start.name.clone(),
                    LineState {
                        base: read(&start.workspace)?,
                        landed: Vec::new(),
                        tries: HashMap::new(),
                        direct: HashMap::new(),
                        installed: HashSet::new(),
                        published: HashMap::new(),
                        aside: HashMap::new(),
                        closed: HashMap::new(),
                    },
                );
            }
            if folder.exists() {
                bail!("{} is left from an earlier run", folder.display());
            }
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("Could not create {}", folder.display()))?;
            let base = state.lines[&start.name]
                .landed
                .last()
                .map_or_else(|| "base".to_owned(), |(id, _, _)| id.clone());
            Ok(Line {
                workspace: start.workspace.clone(),
                name: start.name.clone(),
                base,
                folder,
                log: start.log.clone(),
            })
        })
    }

    fn checkout<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            self.record(Call::Checkout);
            let tree = Self::line_tree(line);
            if !tree.exists() {
                let files = self.read_line(line, LineState::files)?;
                write(&tree, &files)?;
            }
            let tree = tree.canonicalize()?;
            Ok(Workspace {
                root: tree.clone(),
                folder: tree,
            })
        })
    }

    fn history<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<History>> {
        Box::pin(async move {
            self.record(Call::History);
            self.read_line(line, |state| {
                let changes = state
                    .landed
                    .iter()
                    .rev()
                    .map(|(id, message, _)| format!("{id} {message}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut touched: Vec<&String> = state
                    .landed
                    .iter()
                    .flat_map(|(_, _, change)| change.keys())
                    .collect();
                touched.sort();
                touched.dedup();
                let changed = touched
                    .into_iter()
                    .map(|path| format!("{path} | changed"))
                    .collect::<Vec<_>>()
                    .join("\n");
                History { changes, changed }
            })
        })
    }

    fn keep_fix<'a>(
        &'a self,
        line: &'a Line,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            self.record(Call::KeepFix);
            let now = read(&Self::line_tree(line))?;
            let mut state = self.state();
            let id = next_id(&mut state);
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            let change = diff(&line.files(), &now);
            if change.is_empty() {
                return Ok(None);
            }
            line.landed.push((id.clone(), message.to_owned(), change));
            Ok(Some(id))
        })
    }

    fn end<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.record(Call::End);
            remove(&Self::line_tree(line))
        })
    }

    fn open<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            self.record(Call::Open(attempt));
            if self.journal {
                line.log.record(
                    "opened",
                    serde_json::json!({ "task": attempt.task, "number": attempt.number }),
                )?;
            }
            let folder = Self::try_tree(line, attempt);
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            let files = line.files();
            // An agent's folder, kept from its last try, stands on the line
            // as it is now.
            if attempt.agent.is_some() && !line.tries.contains_key(&attempt.task) {
                line.installed.retain(|d| Some(d.agent) != attempt.agent);
                remove(&folder)?;
            }
            let tried = line.tries.entry(attempt.task).or_insert_with(|| Try {
                folder: folder.clone(),
                start: files.clone(),
                last: files,
            });
            if !tried.folder.exists() {
                write(&tried.folder, &tried.last)?;
            }
            Ok(Workspace {
                root: tried.folder.clone(),
                folder: tried.folder.clone(),
            })
        })
    }

    fn find<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<Workspace>>> {
        Box::pin(async move {
            self.record(Call::Find(attempt));
            let folder = Self::try_tree(line, attempt);
            // An agent's folder is the try's only while the try is open.
            if attempt.agent.is_some() {
                let open = self.read_line(line, |state| {
                    state
                        .tries
                        .get(&attempt.task)
                        .is_some_and(|tried| tried.folder == folder)
                })?;
                if !open {
                    return Ok(None);
                }
            }
            Ok(folder.is_dir().then(|| Workspace {
                root: folder.clone(),
                folder,
            }))
        })
    }

    fn complete<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        _message: &'a str,
    ) -> BoxFuture<'a, Result<Completed>> {
        Box::pin(async move {
            self.record(Call::Complete(attempt));
            let mut state = self.state();
            let id = next_id(&mut state);
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            let tried = line
                .tries
                .get_mut(&attempt.task)
                .context("The try isn't open")?;
            let now = read(&tried.folder)?;
            if diff(&tried.last, &now).is_empty() {
                return Ok(Completed::Ready(None));
            }
            tried.last = now;
            Ok(Completed::Ready(Some(id)))
        })
    }

    fn land<'a>(
        &'a self,
        line: &'a Line,
        attempts: &'a [Attempt],
        message: &'a str,
    ) -> BoxFuture<'a, Result<Landed>> {
        Box::pin(async move {
            self.record(Call::Land(attempts.to_vec()));
            let tree = Self::line_tree(line);
            let mut state = self.state();
            let id = next_id(&mut state);
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            let before = line.files();
            let mut files = before.clone();
            for attempt in attempts {
                let Some(tried) = line.tries.get(&attempt.task) else {
                    continue;
                };
                let change = diff(&tried.start, &tried.last);
                let clashes: Vec<String> = change
                    .iter()
                    .filter(|(path, new)| {
                        let then = tried.start.get(*path);
                        let now = files.get(*path);
                        now != then && now != new.as_ref()
                    })
                    .map(|(path, _)| path.clone())
                    .collect();
                if !clashes.is_empty() {
                    return Ok(Landed::Conflict {
                        attempt: *attempt,
                        files: clashes,
                    });
                }
                apply(&mut files, &change);
            }
            let change = diff(&before, &files);
            if change.is_empty() {
                return Ok(Landed::Taken {
                    commit: None,
                    files: Vec::new(),
                });
            }
            if tree.exists() {
                write_change(&tree, &change)?;
            }
            let files = change.keys().map(PathBuf::from).collect();
            line.landed.push((id.clone(), message.to_owned(), change));
            Ok(Landed::Taken {
                commit: Some(id),
                files,
            })
        })
    }

    fn changed<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Vec<PathBuf>>> {
        Box::pin(async move {
            self.record(Call::Changed(attempt));
            let state = self.state();
            let tried = state
                .lines
                .get(&line.name)
                .and_then(|line| line.tries.get(&attempt.task))
                .context("The try isn't open")?;
            Ok(diff(&tried.start, &read(&tried.folder)?)
                .into_keys()
                .map(PathBuf::from)
                .collect())
        })
    }

    fn show<'a>(
        &'a self,
        line: &'a Line,
        commit: &'a str,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            use std::fmt::Write as _;
            self.record(Call::Show(commit.to_owned(), path.to_path_buf()));
            let state = self.state();
            let line = state.lines.get(&line.name).context("No such line")?;
            let path = path.to_str().context("Expected a file name")?;
            let mut before = line.base.get(path);
            for (id, _, change) in &line.landed {
                if id == commit {
                    let after = change.get(path).context("No change at that path")?.as_ref();
                    let old =
                        before.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{path}"));
                    let new = after.map_or_else(|| "/dev/null".to_owned(), |_| format!("b/{path}"));
                    let mut patch = format!("--- {old}\n+++ {new}\n");
                    let range = |text: Option<&String>| {
                        let n = text.map_or(0, |t| t.lines().count());
                        format!("{},{n}", usize::from(n != 0))
                    };
                    let _ = writeln!(patch, "@@ -{} +{} @@", range(before), range(after));
                    for (sign, text) in [('-', before), ('+', after)] {
                        if let Some(text) = text {
                            for line in text.lines() {
                                let _ = writeln!(patch, "{sign}{line}");
                            }
                            if !text.is_empty() && !text.ends_with('\n') {
                                patch.push_str("\\ No newline at end of file\n");
                            }
                        }
                    }
                    return Ok(patch);
                }
                if let Some(value) = change.get(path) {
                    before = value.as_ref();
                }
            }
            bail!("No such change")
        })
    }

    #[cfg(test)]
    fn working<'a>(
        &'a self,
        _line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Vec<crate::Working>>> {
        Box::pin(async move {
            Ok(self
                .saved
                .iter()
                .filter(|(w, _)| w.attempt != attempt)
                .map(|(w, _)| w.clone())
                .collect())
        })
    }

    #[cfg(test)]
    fn show_working<'a>(
        &'a self,
        _line: &'a Line,
        other: Attempt,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            self.saved
                .iter()
                .find(|(w, _)| w.attempt == other && w.path == path)
                .map(|(_, text)| text.clone())
                .context("No saved work")
        })
    }

    fn aside_name(&self, line: &Line, attempt: Attempt) -> String {
        format!("{}.t{}.try{}", line.name, attempt.task, attempt.number)
    }

    fn set_aside<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.record(Call::SetAside(attempt));
            let name = self.aside_name(line, attempt);
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            if line.aside.contains_key(&name) {
                bail!("{name} already exists");
            }
            if let Some(tried) = line.tries.remove(&attempt.task) {
                if attempt.agent.is_none() {
                    remove(&tried.folder)?;
                }
                line.aside.insert(name, diff(&tried.start, &tried.last));
            }
            Ok(())
        })
    }

    fn close<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        keep: Keep,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.record(Call::Close(attempt, keep));
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            if let Some(tried) = line.tries.remove(&attempt.task) {
                // An agent's folder stays for its next try.
                if attempt.agent.is_none() {
                    remove(&tried.folder)?;
                }
                if keep == Keep::Work {
                    line.closed
                        .insert(attempt.task, diff(&tried.start, &tried.last));
                }
            }
            Ok(())
        })
    }

    fn before_tool<'a>(
        &'a self,
        _line: &'a Line,
        attempt: Attempt,
        call: &'a ToolCall,
    ) -> BoxFuture<'a, ToolDecision> {
        Box::pin(async move {
            self.record(Call::BeforeTool {
                attempt,
                tool: call.tool_id.clone(),
            });
            match self.blocked.get(&call.tool_id) {
                Some(reason) => ToolDecision::Block {
                    reason: reason.clone(),
                },
                None => ToolDecision::Proceed,
            }
        })
    }

    fn tools_ended<'a>(
        &'a self,
        _line: &'a Line,
        attempt: Attempt,
        ended: &'a [ToolEnded],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.record(Call::ToolsEnded {
                attempt,
                tools: ended.iter().map(|end| end.call.tool_id.clone()).collect(),
            });
            Ok(())
        })
    }

    fn turn_context<'a>(
        &'a self,
        _line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            self.record(Call::TurnContext(attempt));
            Ok(self.context.clone())
        })
    }

    fn recover<'a>(
        &'a self,
        _line: &'a Line,
        records: &'a [HostRecord],
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.record(Call::Recover(records.to_vec()));
            Ok(())
        })
    }
}

impl MemoryWorkspaces {
    fn read_line<T>(&self, line: &Line, read: impl FnOnce(&LineState) -> T) -> Result<T> {
        let state = self.state();
        let line = state.lines.get(&line.name).context("No such line")?;
        Ok(read(line))
    }
}

fn next_id(state: &mut State) -> String {
    state.last += 1;
    format!("change-{}", state.last)
}

/// The change that takes `from` to `to`, leaving out Snout's own files.
fn diff(from: &Files, to: &Files) -> Change {
    let mut change = Change::new();
    for (path, contents) in to {
        if from.get(path) != Some(contents) {
            change.insert(path.clone(), Some(contents.clone()));
        }
    }
    for path in from.keys() {
        if !to.contains_key(path) {
            change.insert(path.clone(), None);
        }
    }
    change.retain(|path, _| !is_own(path));
    change
}

fn apply(files: &mut Files, change: &Change) {
    for (path, contents) in change {
        match contents {
            Some(contents) => files.insert(path.clone(), contents.clone()),
            None => files.remove(path),
        };
    }
}

fn is_own(path: &str) -> bool {
    path == OWN || path.starts_with(&format!("{OWN}/"))
}

/// Every file under `root` but Git's own folder, by its path in `root`.
fn read(root: &Path) -> Result<Files> {
    let mut files = Files::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let entries = std::fs::read_dir(&folder)
            .with_context(|| format!("Could not read {}", folder.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type()?.is_dir() {
                folders.push(path);
                continue;
            }
            let name = path
                .strip_prefix(root)?
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if !entry.file_type()?.is_file() {
                bail!("Only ordinary files can be kept in memory");
            }
            let contents = std::fs::read_to_string(&path)
                .with_context(|| format!("Could not read {}", path.display()))?;
            files.insert(name, contents);
        }
    }
    Ok(files)
}

fn write(root: &Path, files: &Files) -> Result<()> {
    std::fs::create_dir_all(root)
        .with_context(|| format!("Could not create {}", root.display()))?;
    let change: Change = files
        .iter()
        .map(|(path, contents)| (path.clone(), Some(contents.clone())))
        .collect();
    write_change(root, &change)
}

fn write_change(root: &Path, change: &Change) -> Result<()> {
    for (path, contents) in change {
        let target = root.join(path);
        match contents {
            Some(contents) => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, contents)
                    .with_context(|| format!("Could not write {}", target.display()))?;
            }
            None => remove(&target)?,
        }
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    let removed = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Could not remove {}", path.display())),
    }
}

impl DirectWorkspaces for MemoryWorkspaces {
    fn open_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
    ) -> BoxFuture<'a, Result<Workspace>> {
        Box::pin(async move {
            let folder = line.folder.join(format!("a{}", work.agent));
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            let start = line.files();
            let tried = line.direct.entry(work).or_insert_with(|| Try {
                folder: folder.clone(),
                last: start.clone(),
                start,
            });
            if !line.installed.contains(&work) || !folder.exists() {
                remove(&folder)?;
                write(&folder, &tried.last)?;
                line.installed.insert(work);
            }
            Ok(Workspace {
                root: folder.clone(),
                folder,
            })
        })
    }

    fn save_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
        _: &'a [ToolEnded],
    ) -> BoxFuture<'a, Result<DirectSave>> {
        Box::pin(async move {
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            anyhow::ensure!(line.installed.contains(&work), "Direct work is put away");
            let tried = line.direct.get_mut(&work).context("No direct work")?;
            tried.last = read(&tried.folder)?;
            Ok(DirectSave {
                files: diff(&tried.start, &tried.last)
                    .into_keys()
                    .map(PathBuf::from)
                    .collect(),
                saved_at_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_millis()
                    .try_into()?,
            })
        })
    }

    fn direct_changes<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let state = self.state();
            let tried = state
                .lines
                .get(&line.name)
                .and_then(|l| l.direct.get(&work))
                .context("No direct work")?;
            Ok(serde_json::to_string(&diff(&tried.start, &tried.last))?)
        })
    }

    fn hand_over<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
        to: Attempt,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            anyhow::ensure!(
                to.agent == Some(work.agent) && to.number == 1,
                "The first try must belong to this agent"
            );
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            if line.tries.contains_key(&to.task) {
                return Ok(());
            }
            let tried = line.direct.get(&work).context("No direct work")?;
            remove(&tried.folder)?;
            write(&tried.folder, &tried.last)?;
            line.installed.remove(&work);
            line.tries.insert(
                to.task,
                line.direct.remove(&work).context("No direct work")?,
            );
            Ok(())
        })
    }

    fn discard_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let mut state = self.state();
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            line.installed.remove(&work);
            if let Some(t) = line.direct.remove(&work) {
                line.aside.insert(
                    format!("direct-{}-{}", work.agent, work.number),
                    diff(&t.start, &t.last),
                );
            }
            Ok(())
        })
    }

    fn land_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let tree = Self::line_tree(line);
            let mut state = self.state();
            let id = next_id(&mut state);
            let line = state.lines.get_mut(&line.name).context("No such line")?;
            if let Some(commit) = line.published.get(&work) {
                return Ok(commit.clone());
            }
            let t = line.direct.get(&work).context("No direct work")?;
            let before = line.files();
            let mut files = before.clone();
            let change = diff(&t.start, &t.last);
            let conflicts: Vec<_> = change
                .iter()
                .filter(|(p, new)| {
                    before.get(*p) != t.start.get(*p) && before.get(*p) != new.as_ref()
                })
                .map(|(p, _)| p.clone())
                .collect();
            anyhow::ensure!(
                conflicts.is_empty(),
                "Conflicts in {}",
                conflicts.join(", ")
            );
            apply(&mut files, &change);
            let change = diff(&before, &files);
            let commit = if change.is_empty() {
                None
            } else {
                if tree.exists() {
                    write_change(&tree, &change)?;
                }
                line.landed.push((id.clone(), message.into(), change));
                Some(id)
            };
            line.installed.remove(&work);
            line.direct.remove(&work);
            line.published.insert(work, commit.clone());
            Ok(commit)
        })
    }
}
