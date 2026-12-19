//! The tools every turn takes with it. The turn supplies the task.

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use super::engine::TaskEvents;
use super::log::RunEvent;
use super::{RunTool, TodoFrom, TodoId, TodoState};

/// The task tool schemas for a harness whose process outlives its turn.
/// Only the events of a live task can answer a call.
#[must_use]
pub fn tools() -> Vec<RunTool> {
    let id = json!({"type":"integer","minimum":1});
    let words = json!({"type":"string","minLength":1});
    vec![
        tool(
            "todo_add",
            "Add a step and return its number.",
            json!({"text":words}),
            &["text"],
        ),
        tool(
            "todo_start",
            "Start work on an item.",
            json!({"id":id}),
            &["id"],
        ),
        tool(
            "todo_done",
            "Mark an item you finished done.",
            json!({"id":id}),
            &["id"],
        ),
        tool(
            "todo_drop",
            "Drop an item. Say why for an item you were given.",
            json!({"id":id,"reason":words}),
            &["id"],
        ),
        tool(
            "ask",
            "Ask a question. Give choices if you have them and say which you favour and why.",
            json!({"question":words,"choices":{"type":"array","items":words},"lean":words}),
            &["question"],
        ),
        tool(
            "changes_others",
            "List files other agents changed since you last looked.",
            json!({}),
            &[],
        ),
        tool(
            "changes_show",
            "Read another task's change to a listed file.",
            json!({"task":id,"path":words}),
            &["task", "path"],
        ),
        tool("todo_list", "Read this task's to-do list.", json!({}), &[]),
    ]
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> RunTool {
    RunTool {
        name: name.into(),
        description: description.into(),
        input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
    }
}

impl TaskEvents {
    pub(super) async fn call_tool(&self, tool: &str, input: &Value) -> Result<Value> {
        self.current(&self.inner.book())?;
        let spec = tools()
            .into_iter()
            .find(|t| t.name == tool)
            .context("Unknown run tool")?;
        let args = input.as_object().context("Expected an object")?;
        ensure!(
            args.keys()
                .all(|key| spec.input_schema["properties"].get(key).is_some()),
            "Unknown argument"
        );
        let task = self.task;
        match tool {
            "ask" => self.question(input).await,
            "changes_others" => Ok(json!(self.others(false).await?)),
            "changes_show" => {
                let other = serde_json::from_value(input["task"].clone())?;
                let path = std::path::Path::new(words(&input["path"])?);
                Ok(json!(self.show(other, path).await?))
            }
            "todo_list" => Ok(json!(self.current(&self.inner.book())?.list(task))),
            "todo_add" => {
                let text = words(&input["text"])?.to_owned();
                self.inner.record_with(|book| {
                    let todo = TodoId(self.current(book)?.last_todo + 1);
                    Ok((
                        RunEvent::TodoAdded {
                            task,
                            todo,
                            text,
                            from: TodoFrom::Agent,
                            announce: false,
                        },
                        json!(todo),
                    ))
                })
            }
            "todo_start" | "todo_done" | "todo_drop" => {
                let todo = serde_json::from_value::<TodoId>(input["id"].clone())?;
                let reason = input
                    .get("reason")
                    .map(words)
                    .transpose()?
                    .map(str::to_owned);
                self.inner.record_with(|book| {
                    let item = self
                        .current(book)?
                        .todos
                        .iter()
                        .find(|t| t.id == todo)
                        .context("No such item")?;
                    ensure!(
                        !matches!(item.from, TodoFrom::Engine(_)),
                        "Only the engine can close this item"
                    );
                    ensure!(
                        !matches!(
                            item.state,
                            TodoState::Held | TodoState::Absorbed | TodoState::Dropped { .. }
                        ),
                        "That item is no longer yours to do"
                    );
                    let state = match tool {
                        "todo_start" => TodoState::Doing,
                        "todo_done" => TodoState::Done,
                        _ => {
                            ensure!(
                                reason.is_some() || item.from == TodoFrom::Agent,
                                "Say why you dropped this item"
                            );
                            TodoState::Dropped { reason }
                        }
                    };
                    Ok((RunEvent::TodoMoved { task, todo, state }, json!(true)))
                })
            }
            _ => bail!("Unknown run tool"),
        }
    }
}

pub(super) fn words(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("Expected nonempty text")
}
