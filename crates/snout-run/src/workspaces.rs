//! Where a run's agents work and how their work lands, named for the moments
//! of a run rather than for a mechanism. The run decides when; the answer
//! decides how.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use futures::future::BoxFuture;
use snout::server::{ToolCall, ToolDecision, ToolEnded};

/// Gives a run's tasks somewhere to work, keeps what they did, and lands it
/// on the line the run builds.
///
/// An answer never changes the person's own checkout: its `HEAD`, its index
/// and its working files are the same after any call as before it.
pub trait Workspaces: Send + Sync {
    /// Some hosts can check a chain and publish its passing prefix in one move.
    fn batches(&self) -> Option<&dyn Batches> {
        None
    }

    /// A turn stopped writing, including one that pauses for help.
    fn turn_ended<'a>(&'a self, _line: &'a Line, _attempt: Attempt) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// The paths still awaiting a verified resolution, when the host keeps conflicts.
    fn conflicts<'a>(
        &'a self,
        _line: &'a Line,
        _attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<Vec<PathBuf>>>> {
        Box::pin(async { Ok(None) })
    }

    /// An answer that can keep work without a task in the agent's folder.
    fn direct(&self) -> Option<&dyn DirectWorkspaces> {
        None
    }

    // The line a run lands on.

    /// Start a run's line from `start.base`, or from the workspace's current
    /// commit. Fails when the line exists, or when its folder is left from an
    /// earlier run.
    fn begin<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>>;

    /// Take a line that already exists as the run's, keeping what is on it:
    /// the run's work lands on top. Fails when the line is missing, when its
    /// folder is left from an earlier run, or when the person has it out in
    /// a folder of their own, which the reason names.
    fn adopt<'a>(&'a self, start: &'a LineStart) -> BoxFuture<'a, Result<Line>>;

    /// The line's own folder, where checks and fixes run. Made when missing,
    /// kept when there. Called each time a run starts or carries on.
    fn checkout<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<Workspace>>;

    /// What has landed on the line since it began, for the model that checks
    /// the run's goal.
    fn history<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<History>>;

    /// Keep what a fix changed in the line's folder. `None` when nothing
    /// changed.
    fn keep_fix<'a>(
        &'a self,
        line: &'a Line,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>>;

    /// The run is done. Its own folder goes; the line stays.
    fn end<'a>(&'a self, line: &'a Line) -> BoxFuture<'a, Result<()>>;

    // One try at a task.

    /// A folder for this try, standing on the line. Made when missing, kept
    /// with its work when there. A try with an agent works in that agent's
    /// folder, which its earlier tries used and closing a try doesn't take
    /// away; it stands on the line as it is now.
    fn open<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<Workspace>>;

    /// The try's folder as it stands, without making one: `None` when it has
    /// none now.
    fn find<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<Workspace>>>;

    /// The try's turn ended. Keep its work. `Ready(None)` when nothing
    /// changed. `Back` hands the agent something to do first; the default
    /// answer never does.
    fn complete<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Completed>>;

    /// Put the kept work of these tries on the line, in order, as one change.
    /// On a conflict nothing changes, and the try and its files are named.
    fn land<'a>(
        &'a self,
        line: &'a Line,
        attempts: &'a [Attempt],
        message: &'a str,
    ) -> BoxFuture<'a, Result<Landed>>;

    /// The name a try's work is kept under when it is set aside. Pure, so the
    /// run can write its log line before it acts.
    fn aside_name(&self, line: &Line, attempt: Attempt) -> String;

    /// Keep this try's work under [`Workspaces::aside_name`] and free its
    /// folder, so the next try starts from the line.
    fn set_aside<'a>(&'a self, line: &'a Line, attempt: Attempt) -> BoxFuture<'a, Result<()>>;

    /// The try's folder goes, or, for a try with an agent, is freed for that
    /// agent's next try. With [`Keep::Work`] its kept work stays reachable.
    fn close<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        keep: Keep,
    ) -> BoxFuture<'a, Result<()>>;

    // Hooks at moments in a try's turn. The default answers do nothing.

    /// A tool is about to run in this try's folder, once allowed. A block's
    /// reason goes to the agent.
    fn before_tool<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        call: &'a ToolCall,
    ) -> BoxFuture<'a, ToolDecision> {
        let _ = (line, attempt, call);
        Box::pin(async { ToolDecision::Proceed })
    }

    /// A batch of tool calls in this try's folder ended. Awaited before the
    /// agent goes on when its harness holds its loop.
    fn tools_ended<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
        ended: &'a [ToolEnded],
    ) -> BoxFuture<'a, Result<()>> {
        let _ = (line, attempt, ended);
        Box::pin(async { Ok(()) })
    }

    /// The paths this try has changed since it opened.
    fn changed<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Vec<PathBuf>>> {
        let _ = (line, attempt);
        Box::pin(async { Ok(Vec::new()) })
    }

    /// One file's diff in a change that landed on the line.
    fn show<'a>(
        &'a self,
        line: &'a Line,
        commit: &'a str,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<String>> {
        let _ = (line, commit, path);
        Box::pin(async { anyhow::bail!("This answer keeps no diffs") })
    }

    /// Other open tries' changes that haven't landed.
    fn working<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Vec<Working>>> {
        let _ = (line, attempt);
        Box::pin(async { Ok(Vec::new()) })
    }

    /// What the other try last saved at this path.
    fn show_working<'a>(
        &'a self,
        line: &'a Line,
        other: Attempt,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<String>> {
        let _ = (line, other, path);
        Box::pin(async { anyhow::bail!("This answer keeps no work that has not landed") })
    }

    /// Text to put before this try's next prompt.
    fn turn_context<'a>(
        &'a self,
        line: &'a Line,
        attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<String>>> {
        let _ = (line, attempt);
        Box::pin(async { Ok(None) })
    }

    /// The run starts, its log read: called once, before its first step,
    /// with the records the answer wrote through [`Line::log`] in earlier
    /// starts, in order. A fresh run has none.
    fn recover<'a>(
        &'a self,
        line: &'a Line,
        records: &'a [HostRecord],
    ) -> BoxFuture<'a, Result<()>> {
        let _ = (line, records);
        Box::pin(async { Ok(()) })
    }
}

/// How to start a run's line.
#[derive(Clone, Debug)]
pub struct LineStart {
    /// The person's own checkout.
    pub workspace: PathBuf,
    /// The line's name, such as `plan/<slug>`, or the name of the line to
    /// adopt.
    pub name: String,
    /// A commit id to start from, or `None` for the workspace's current
    /// commit. An adopted line starts from where it is.
    pub base: Option<String>,
    /// What names the run among the workspace's runs, such as its slug; its
    /// folders are made under it.
    pub key: String,
    /// The run's log, which the line [`begin`](Workspaces::begin) makes
    /// carries.
    pub log: HostLog,
}

/// A run's line, as its log keeps it.
#[derive(Clone, Debug)]
pub struct Line {
    /// The person's own checkout.
    pub workspace: PathBuf,
    pub name: String,
    /// The commit the line started from, or where it stood when adopted.
    pub base: String,
    /// Where the run's folders are.
    pub folder: PathBuf,
    /// Where the answer writes down steps of its own, to read back through
    /// [`Workspaces::recover`] when the run starts again.
    pub log: HostLog,
}

/// A line of the run's log an answer wrote. The run keeps it and never
/// reads its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRecord {
    pub kind: String,
    pub body: serde_json::Value,
}

/// Writes an answer's records into the run's log.
#[derive(Clone)]
pub struct HostLog(Arc<WriteRecord>);

/// Writes one record and returns once it is kept.
type WriteRecord = dyn Fn(&HostRecord) -> Result<()> + Send + Sync;

impl HostLog {
    /// A log that writes each record with `write`, which returns once the
    /// record is kept.
    pub fn new(write: impl Fn(&HostRecord) -> Result<()> + Send + Sync + 'static) -> Self {
        Self(Arc::new(write))
    }

    /// A log that keeps nothing, for a line outside a run.
    #[must_use]
    pub fn discard() -> Self {
        Self::new(|_| Ok(()))
    }

    /// Append a record and sync it, like any other line of the run's log.
    pub fn record(&self, kind: impl Into<String>, body: serde_json::Value) -> Result<()> {
        (self.0)(&HostRecord {
            kind: kind.into(),
            body,
        })
    }
}

impl std::fmt::Debug for HostLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostLog")
    }
}

/// One try at a task: its number in the run, and which try it is, counted
/// from 1. A new try starts when the last one's work is set aside.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Attempt {
    pub task: u32,
    pub number: u32,
    /// The agent that makes the try, for a run whose agents outlive their
    /// tasks: the try works in that agent's folder, since an agent's
    /// conversation belongs to the folder it ran in. `None` gives the task a
    /// folder of its own.
    pub agent: Option<u32>,
}

impl Attempt {
    /// Try `number` at `task`, in a folder of the task's own.
    #[must_use]
    pub fn new(task: u32, number: u32) -> Self {
        Self {
            task,
            number,
            agent: None,
        }
    }
}

/// A folder an agent or a check works in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    /// The whole folder, which a check may write in.
    pub folder: PathBuf,
    /// Where the work happens: the workspace's own folder inside it.
    pub root: PathBuf,
}

/// What a try's turn came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Completed {
    /// Its work is kept under this id, or it changed nothing.
    Ready(Option<String>),
    /// The agent has this to do before its work is kept.
    Back(String),
}

/// A path another open try changed, and when it last saved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Working {
    pub attempt: Attempt,
    pub path: PathBuf,
    /// Milliseconds since the Unix epoch.
    pub saved_at_ms: u64,
}

/// What landing tries came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Landed {
    /// The change's id, or `None` when nothing changed.
    Taken {
        commit: Option<String>,
        files: Vec<PathBuf>,
    },
    /// This try's work doesn't apply on top of the others'. Nothing changed.
    Conflict {
        attempt: Attempt,
        files: Vec<String>,
    },
}

/// What stays of a try when its folder goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Work,
    Nothing,
}

/// What has landed on a line, as a person reads it. Either part is empty
/// when nothing landed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// The changes, one line each, newest first.
    pub changes: String,
    /// What they changed, file by file.
    pub changed: String,
}

/// The agent and the first message of work that belongs to no task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct DirectAttempt {
    pub agent: u32,
    pub number: u32,
}

/// The files that differ from the start of a direct attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirectSave {
    pub files: Vec<PathBuf>,
    pub saved_at_ms: u64,
}

/// Direct work shares the agent's folder with its tasks. Opening a task
/// leaves the saved direct work intact. Opening direct work restores it.
/// A restart may repeat any call, including one whose result was lost.
pub trait DirectWorkspaces: Send + Sync {
    /// The same admission boundary as a task has, for work without a task.
    fn before_direct_tool<'a>(
        &'a self,
        _line: &'a Line,
        _work: DirectAttempt,
        _call: &'a ToolCall,
    ) -> BoxFuture<'a, ToolDecision> {
        Box::pin(async { ToolDecision::Proceed })
    }

    fn open_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
    ) -> BoxFuture<'a, Result<Workspace>>;
    /// Save at a tool boundary or the end of a turn.
    fn save_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
        ended: &'a [ToolEnded],
    ) -> BoxFuture<'a, Result<DirectSave>>;
    /// The saved changes for the host to read when making a task.
    fn direct_changes<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
    ) -> BoxFuture<'a, Result<String>>;
    /// Merge the saved work at the current tip and advance it conditionally.
    /// A refusal names any conflicting files and leaves the attempt open.
    fn land_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
        message: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>>>;
    /// The first try of a new task takes this attempt as it stands.
    fn hand_over<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
        to: Attempt,
    ) -> BoxFuture<'a, Result<()>>;
    /// Close the attempt, keeping its work for collection.
    fn discard_direct<'a>(
        &'a self,
        line: &'a Line,
        work: DirectAttempt,
    ) -> BoxFuture<'a, Result<()>>;
}

/// A frozen source in completion order.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Frozen {
    pub attempt: Attempt,
    pub message: String,
    pub eval: crate::run::Eval,
}

/// A revision pinned for checking. A published batch must use its original
/// receipts even if the host changed its runners before restarting.
pub struct Candidate {
    pub commit: String,
    pub tree: String,
    pub checked: Option<Receipt>,
    pub published: bool,
}

use crate::evals::Receipt;

/// A conflict at the head goes back to its agent. A later conflict
/// shortens the chain so the preceding work can land first.
pub enum Staged {
    Ready(Vec<Candidate>),
    Back(String),
}

/// One member of a published prefix, relative to its own parent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub commit: String,
    pub files: Vec<PathBuf>,
}

/// The exact revision on which a check runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub commit: String,
    pub tree: String,
    pub parent: Option<String>,
    pub files: Vec<PathBuf>,
}

/// What came of putting landed commits on another commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Composed {
    /// The end of the branch this made. It is the commit it started from
    /// when that had every change already.
    Ready(String),
    /// This one doesn't apply there, for these files.
    Conflict { commit: String, files: Vec<PathBuf> },
}

/// An id names one ordered group for the lifetime of the line. Repeating
/// stage after a restart must give the same commits and any saved receipts.
/// After staging, opening the agent's next task may displace a frozen
/// source. Keep its snapshot for publication or for a return to its agent.
/// Only publish may advance the line. A lost comparison returns None.
/// Repeating a successful publication returns its original members.
pub trait Batches: Send + Sync {
    /// Read the current tip or a pinned revision, including its first parent.
    fn revision<'a>(
        &'a self,
        line: &'a Line,
        commit: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Revision>>;
    /// The commit the try's folder started from, with its tree, while the
    /// try is open. A host that doesn't know answers None, and the run
    /// checks no base for the try.
    fn base<'a>(
        &'a self,
        _line: &'a Line,
        _attempt: Attempt,
    ) -> BoxFuture<'a, Result<Option<Revision>>> {
        Box::pin(async { Ok(None) })
    }
    /// Put `commits` of the line's history on `onto`, in their order: a
    /// commit in the line's history, or the end of another branch made here.
    /// The line stays where it is. The same request gives the same commits,
    /// also after a restart, and `revision` and `evaluator` know them.
    fn compose<'a>(
        &'a self,
        _line: &'a Line,
        _onto: &'a str,
        _commits: &'a [String],
    ) -> BoxFuture<'a, Result<Composed>> {
        Box::pin(async { anyhow::bail!("This host cannot make a branch from landed commits") })
    }
    /// Remove the unchecked mark from this landed revision. Repeatable.
    fn checked_landing<'a>(&'a self, line: &'a Line, commit: &'a str) -> BoxFuture<'a, Result<()>>;
    fn stage<'a>(
        &'a self,
        line: &'a Line,
        id: u64,
        sources: &'a [Frozen],
    ) -> BoxFuture<'a, Result<Staged>>;
    /// Prepare one leased slot on the exact candidate. Only local runners ask.
    fn evaluator<'a>(
        &'a self,
        line: &'a Line,
        slot: usize,
        commit: &'a str,
    ) -> BoxFuture<'a, Result<Workspace>>;
    fn checked<'a>(
        &'a self,
        line: &'a Line,
        id: u64,
        receipt: &'a Receipt,
    ) -> BoxFuture<'a, Result<()>>;
    fn publish<'a>(
        &'a self,
        line: &'a Line,
        id: u64,
        passed: &'a [Receipt],
    ) -> BoxFuture<'a, Result<Option<Vec<Published>>>>;
}
