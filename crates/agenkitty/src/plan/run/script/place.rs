//! Put one more task into a plan's script, as the person or the coordinator
//! wrote it: the rest of the script stays as it is.

use std::ops::Range;

use super::{ScriptTask, Step};

/// Where a new task goes in a script's steps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Into a group that hasn't started.
    Group(String),
    /// Into a group of its own, right after this one.
    After { last: String, name: String },
    /// Into a group of its own at the end, where the checks that ended the
    /// plan run once more.
    End { name: String, checks: Vec<Step> },
}

/// The steps with `task` in its place.
pub(crate) fn placed(steps: &[Step], place: &Place, task: &ScriptTask) -> Vec<Step> {
    let mut steps = steps.to_vec();
    let alone = |name: &String| Step::Group {
        name: name.clone(),
        tasks: vec![task.clone()],
    };
    match place {
        Place::Group(letter) => {
            for step in &mut steps {
                if let Step::Group { name, tasks } = step
                    && name == letter
                {
                    tasks.push(task.clone());
                }
            }
        }
        Place::After { last, name } => {
            let at = steps
                .iter()
                .position(|step| matches!(step, Step::Group { name, .. } if name == last))
                .map_or(steps.len(), |at| at + 1);
            steps.insert(at, alone(name));
        }
        Place::End { name, checks } => {
            steps.push(alone(name));
            steps.extend(checks.iter().cloned());
        }
    }
    steps
}

fn js(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

fn on(machine: Option<&String>) -> String {
    machine.map_or_else(String::new, |machine| {
        format!(", {{ on: {} }}", js(machine))
    })
}

fn task_call(task: &ScriptTask) -> String {
    format!(
        "task({}, {}, {}{})",
        task.number,
        js(&task.model),
        js(task.effort.as_str()),
        on(task.on.as_ref())
    )
}

fn step_text(step: &Step) -> String {
    match step {
        Step::Group { name, tasks } => {
            let tasks: String = tasks
                .iter()
                .map(|task| format!("  {},\n", task_call(task)))
                .collect();
            format!("await group({}, [\n{tasks}]);\n", js(name))
        }
        Step::Check {
            command,
            on: machine,
        } => {
            format!("await check({}{});\n", js(command), on(machine.as_ref()))
        }
    }
}

/// `steps` as a script of their own.
pub(crate) fn written(steps: &[Step]) -> String {
    steps.iter().map(step_text).collect::<Vec<_>>().join("\n")
}

/// `source` with `task` in its place, when the script's own calls show
/// where that is. The caller reads the result to see that it says so.
pub(crate) fn edited(source: &str, place: &Place, task: &ScriptTask) -> Option<String> {
    let alone = |name: &String| {
        step_text(&Step::Group {
            name: name.clone(),
            tasks: vec![task.clone()],
        })
    };
    let mut text = source.to_owned();
    match place {
        Place::Group(name) => {
            let call = group_call(source, name)?;
            let inside = &source[call.clone()];
            let close = call.start + inside.rfind(']')?;
            let before = source[..close].trim_end();
            // A comment there can hide the last comma, so the comma that
            // may be missing goes with the new task.
            let comma = match before.chars().last()? {
                ',' | '[' => "",
                _ => ",",
            };
            text.replace_range(
                before.len()..close,
                &format!("{comma}\n  {},\n", task_call(task)),
            );
        }
        Place::After { last, name } => {
            let end = group_call(source, last)?.end;
            text.insert_str(end, &format!("\n\n{}", alone(name).trim_end()));
        }
        Place::End { name, checks } => {
            let kept = text.trim_end().len();
            text.truncate(kept);
            text.push_str("\n\n");
            text.push_str(&alone(name));
            for check in checks {
                text.push('\n');
                text.push_str(&step_text(check));
            }
        }
    }
    Some(text)
}

/// The `group("<name>", …)` call, with the `;` after it.
fn group_call(source: &str, name: &str) -> Option<Range<usize>> {
    let code = code_only(source);
    let mut from = 0;
    while let Some(found) = code[from..].find("group(") {
        let start = from + found;
        from = start + "group(".len();
        let word = code[..start]
            .chars()
            .last()
            .is_some_and(|before| before.is_alphanumeric() || before == '_' || before == '.');
        let named = source[from..].trim_start();
        let quoted = ['"', '\'', '`']
            .iter()
            .any(|quote| named.starts_with(&format!("{quote}{name}{quote}")));
        if word || !quoted {
            continue;
        }
        let mut depth = 1;
        for (at, char) in code[from..].char_indices() {
            match char {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                let end = from + at + 1;
                return Some(start..end + usize::from(code[end..].starts_with(';')));
            }
        }
        return None;
    }
    None
}

/// `source` with what its strings and comments say blanked out, byte for
/// byte, so a place in one is the same place in the other.
fn code_only(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let end = match bytes[at] {
            quote @ (b'"' | b'\'' | b'`') => {
                let mut end = at + 1;
                while end < bytes.len() && bytes[end] != quote {
                    end += 1 + usize::from(bytes[end] == b'\\');
                }
                end + 1
            }
            b'/' if rest.starts_with(b"//") => rest
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |line| at + line),
            b'/' if rest.starts_with(b"/*") => rest
                .windows(2)
                .position(|pair| pair == b"*/")
                .map_or(bytes.len(), |close| at + close + 2),
            _ => {
                at += 1;
                continue;
            }
        };
        let end = end.min(bytes.len());
        out[at..end].fill(b' ');
        at = end;
    }
    // Only whole strings and comments were blanked, so it is text still.
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use agenkitty_core::plan::{PlanEffort, parse};

    use super::super::plan_steps;
    use super::*;

    const PLAN: &str = "---\nplan: p\nstate: running\ncoordinator:\n  model: local/a\n  effort: low\nworkers:\n  models: [local/*]\n  effort: high\nat_once: 2\nanswers: all\n---\n\n# P\n\n## Goal\nG\n\n## Tasks\n\n### A · now\n- [ ] 1 One\n\n### B · after A\n- [ ] 2 Two\n";

    const SCRIPT: &str = "// group(\"B\", [ is below
await group(\"A\", [task(1, \"local/a\", \"low\")])
await check('echo \"group(\\'B\\', [\"')
await group( 'B', [
  task(2, \"local/a\", \"low\") // the last one ]
]);
await check(\"just test\");
";

    fn task() -> ScriptTask {
        ScriptTask {
            number: 3,
            model: "local/a".to_owned(),
            effort: PlanEffort::Medium,
            on: None,
        }
    }

    #[test]
    fn a_task_goes_into_the_script_as_it_was_written() {
        let read = |plan: &str, script: &str| {
            let plan = parse(plan).expect("the plan parses");
            plan_steps(&plan, script, Arc::new(AtomicBool::new(false)))
        };
        let steps = read(PLAN, SCRIPT).expect("the script reads");
        let in_b = format!("{PLAN}- [ ] 3 Three\n");
        let in_c = format!("{PLAN}\n### C · after B\n- [ ] 3 Three\n");
        let name = "C".to_owned();
        for (plan, place) in [
            (
                &in_c,
                Place::After {
                    last: "B".to_owned(),
                    name: name.clone(),
                },
            ),
            (
                &in_c,
                Place::End {
                    name,
                    checks: steps[3..].to_vec(),
                },
            ),
        ] {
            let script = edited(SCRIPT, &place, &task()).expect("a place");
            assert!(script.contains("// group(\"B\", [ is below"));
            let wanted = placed(&steps, &place, &task());
            assert_eq!(read(plan, &script).expect("it reads"), wanted, "{script}");
            assert_eq!(read(plan, &written(&wanted)).expect("it reads"), wanted);
        }
        // The comma this list lacks can't follow the comment that ends it,
        // so reading it back is what tells; without the comment it works.
        let place = Place::Group("B".to_owned());
        let wanted = placed(&steps, &place, &task());
        let plain = SCRIPT.replace(" // the last one ]", "");
        let script = edited(&plain, &place, &task()).expect("a place");
        assert_eq!(read(&in_b, &script).expect("it reads"), wanted, "{script}");
        let hidden = edited(SCRIPT, &place, &task()).expect("a place");
        assert!(read(&in_b, &hidden).map_or(true, |steps| steps != wanted));
    }
}
