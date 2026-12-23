use std::collections::HashSet;

use super::model::{
    AnswersPolicy, CoordinatorSpec, Decision, OpenQuestion, Plan, PlanEffort, PlanFrontMatter,
    PlanGroup, PlanParseError, PlanState, PlanTask, ProgressKind, ProgressNote, QuestionChoice,
    TaskStatus, WorkersSpec, is_valid_slug,
};

/// Strictly parse a plan Markdown document, returning a 1-based line number on
/// any rule violation.
pub fn parse(input: &str) -> Result<Plan, PlanParseError> {
    let lines: Vec<&str> = input.lines().collect();
    if lines.is_empty() {
        return Err(PlanParseError::new(1, "plan file is empty"));
    }
    if lines[0].trim() != "---" {
        return Err(PlanParseError::new(
            1,
            "plan file must start with `---` front matter",
        ));
    }

    let close_idx = lines
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(idx, line)| (line.trim() == "---").then_some(idx))
        .ok_or_else(|| PlanParseError::new(1, "unterminated `---` front matter"))?;

    let front_matter = parse_front_matter(&lines[1..close_idx], close_idx + 1)?;
    parse_body(&lines, close_idx + 1, front_matter)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FmBlock {
    Coordinator,
    Workers,
    WorkersModels,
    Machines,
}

fn parse_front_matter(
    fm_lines: &[&str],
    closing_line: usize,
) -> Result<PlanFrontMatter, PlanParseError> {
    let mut seen_top = HashSet::new();
    let mut plan: Option<String> = None;
    let mut state: Option<PlanState> = None;
    let mut coord_model: Option<String> = None;
    let mut coord_effort: Option<PlanEffort> = None;
    let mut coord_seen = HashSet::new();
    let mut coord_line: Option<usize> = None;
    let mut workers_models: Option<Vec<String>> = None;
    let mut workers_effort: Option<PlanEffort> = None;
    let mut workers_seen = HashSet::new();
    let mut workers_line: Option<usize> = None;
    let mut at_once: Option<usize> = None;
    let mut answers: Option<AnswersPolicy> = None;
    let mut budget: Option<f64> = None;
    let mut machines: Vec<String> = Vec::new();
    let mut branch: Option<String> = None;
    let mut base: Option<String> = None;
    let mut session: Option<String> = None;

    let mut block: Option<FmBlock> = None;

    for (offset, raw) in fm_lines.iter().enumerate() {
        let line_no = offset + 2;
        let stripped = strip_yaml_comment(raw);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = leading_spaces(stripped);
        if indent == 0 {
            block = None;
            let (key, val) = split_key_value(trimmed, line_no)?;
            if !seen_top.insert(key.to_owned()) {
                return Err(PlanParseError::new(
                    line_no,
                    format!("duplicate front-matter key `{key}`"),
                ));
            }
            match key {
                "plan" => {
                    let slug = unquote(val);
                    if !is_valid_slug(&slug) {
                        return Err(PlanParseError::new(
                            line_no,
                            format!("invalid plan slug `{slug}`"),
                        ));
                    }
                    plan = Some(slug);
                }
                "state" => {
                    let value = unquote(val);
                    let parsed = PlanState::parse(&value).ok_or_else(|| {
                        PlanParseError::new(
                            line_no,
                            format!(
                                "invalid state `{value}`; expected planning, running, paused, done, or stopped"
                            ),
                        )
                    })?;
                    state = Some(parsed);
                }
                "coordinator" => {
                    coord_line = Some(line_no);
                    if val.is_empty() {
                        block = Some(FmBlock::Coordinator);
                    } else if val.starts_with('{') && val.ends_with('}') {
                        for (k, v) in parse_inline_map(val, line_no)? {
                            apply_coordinator_field(
                                &k,
                                &v,
                                line_no,
                                &mut coord_seen,
                                &mut coord_model,
                                &mut coord_effort,
                            )?;
                        }
                    } else {
                        return Err(PlanParseError::new(
                            line_no,
                            "coordinator must be a mapping with `model` and `effort`",
                        ));
                    }
                }
                "workers" => {
                    workers_line = Some(line_no);
                    if val.is_empty() {
                        block = Some(FmBlock::Workers);
                    } else if val.starts_with('{') && val.ends_with('}') {
                        for (k, v) in parse_inline_map(val, line_no)? {
                            apply_workers_field(
                                &k,
                                &v,
                                line_no,
                                &mut workers_seen,
                                &mut workers_models,
                                &mut workers_effort,
                            )?;
                        }
                    } else {
                        return Err(PlanParseError::new(
                            line_no,
                            "workers must be a mapping with `models` and `effort`",
                        ));
                    }
                }
                "at_once" => {
                    let value = unquote(val);
                    let count: usize = value.parse().map_err(|_| {
                        PlanParseError::new(
                            line_no,
                            format!("`at_once` must be a positive integer, got `{value}`"),
                        )
                    })?;
                    if count == 0 {
                        return Err(PlanParseError::new(line_no, "`at_once` must be at least 1"));
                    }
                    at_once = Some(count);
                }
                "answers" => {
                    let value = unquote(val);
                    let policy = AnswersPolicy::parse(&value).ok_or_else(|| {
                        PlanParseError::new(
                            line_no,
                            format!(
                                "invalid answers policy `{value}`; expected all, not-critical, or none"
                            ),
                        )
                    })?;
                    answers = Some(policy);
                }
                "budget" => {
                    let value = unquote(val);
                    let amount: f64 = value.parse().map_err(|_| {
                        PlanParseError::new(
                            line_no,
                            format!("`budget` must be a positive number, got `{value}`"),
                        )
                    })?;
                    if !amount.is_finite() || amount <= 0.0 {
                        return Err(PlanParseError::new(
                            line_no,
                            "`budget` must be a finite positive number",
                        ));
                    }
                    budget = Some(amount);
                }
                "machines" => {
                    if val.is_empty() {
                        block = Some(FmBlock::Machines);
                    } else {
                        machines = parse_inline_list(val, line_no, "machines")?;
                    }
                }
                "branch" => {
                    let value = unquote(val);
                    if value.is_empty() {
                        return Err(PlanParseError::new(line_no, "`branch` cannot be empty"));
                    }
                    branch = Some(value);
                }
                "base" => {
                    let value = unquote(val);
                    if value.is_empty() {
                        return Err(PlanParseError::new(line_no, "`base` cannot be empty"));
                    }
                    base = Some(value);
                }
                "session" => {
                    let value = unquote(val);
                    if value.is_empty() {
                        return Err(PlanParseError::new(line_no, "`session` cannot be empty"));
                    }
                    session = Some(value);
                }
                other => {
                    return Err(PlanParseError::new(
                        line_no,
                        format!("unknown front-matter key `{other}`"),
                    ));
                }
            }
        } else {
            match block {
                Some(FmBlock::Coordinator) => {
                    let (k, v) = split_key_value(trimmed, line_no)?;
                    apply_coordinator_field(
                        k,
                        v,
                        line_no,
                        &mut coord_seen,
                        &mut coord_model,
                        &mut coord_effort,
                    )?;
                }
                Some(FmBlock::Workers) => {
                    let (k, v) = split_key_value(trimmed, line_no)?;
                    if k == "models" && v.is_empty() {
                        if !workers_seen.insert("models".to_owned()) {
                            return Err(PlanParseError::new(
                                line_no,
                                "duplicate workers key `models`",
                            ));
                        }
                        workers_models = Some(Vec::new());
                        block = Some(FmBlock::WorkersModels);
                    } else {
                        apply_workers_field(
                            k,
                            v,
                            line_no,
                            &mut workers_seen,
                            &mut workers_models,
                            &mut workers_effort,
                        )?;
                    }
                }
                Some(FmBlock::WorkersModels) => {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let item = unquote(item.trim());
                        if item.is_empty() {
                            return Err(PlanParseError::new(
                                line_no,
                                "worker model entry cannot be empty",
                            ));
                        }
                        workers_models.get_or_insert_with(Vec::new).push(item);
                    } else {
                        block = Some(FmBlock::Workers);
                        let (k, v) = split_key_value(trimmed, line_no)?;
                        apply_workers_field(
                            k,
                            v,
                            line_no,
                            &mut workers_seen,
                            &mut workers_models,
                            &mut workers_effort,
                        )?;
                    }
                }
                Some(FmBlock::Machines) => {
                    let Some(item) = trimmed.strip_prefix("- ") else {
                        return Err(PlanParseError::new(
                            line_no,
                            "expected `- <machine>` entry under `machines`",
                        ));
                    };
                    let item = unquote(item.trim());
                    if item.is_empty() {
                        return Err(PlanParseError::new(
                            line_no,
                            "machine entry cannot be empty",
                        ));
                    }
                    machines.push(item);
                }
                None => {
                    return Err(PlanParseError::new(
                        line_no,
                        "unexpected indentation in front matter",
                    ));
                }
            }
        }
    }

    let plan = plan.ok_or_else(|| {
        PlanParseError::new(closing_line, "missing required front-matter key `plan`")
    })?;
    let state = state.ok_or_else(|| {
        PlanParseError::new(closing_line, "missing required front-matter key `state`")
    })?;
    let coord_err_line = coord_line.unwrap_or(closing_line);
    let coordinator = CoordinatorSpec {
        model: coord_model.ok_or_else(|| {
            PlanParseError::new(
                coord_err_line,
                "missing required `coordinator.model` in front matter",
            )
        })?,
        effort: coord_effort.ok_or_else(|| {
            PlanParseError::new(
                coord_err_line,
                "missing required `coordinator.effort` in front matter",
            )
        })?,
    };
    let workers_err_line = workers_line.unwrap_or(closing_line);
    let models = workers_models.ok_or_else(|| {
        PlanParseError::new(
            workers_err_line,
            "missing required `workers.models` in front matter",
        )
    })?;
    if models.is_empty() {
        return Err(PlanParseError::new(
            workers_err_line,
            "`workers.models` must list at least one model pattern",
        ));
    }
    let workers = WorkersSpec {
        models,
        effort: workers_effort.ok_or_else(|| {
            PlanParseError::new(
                workers_err_line,
                "missing required `workers.effort` in front matter",
            )
        })?,
    };
    let at_once = at_once.ok_or_else(|| {
        PlanParseError::new(closing_line, "missing required front-matter key `at_once`")
    })?;
    let answers = answers.ok_or_else(|| {
        PlanParseError::new(closing_line, "missing required front-matter key `answers`")
    })?;

    Ok(PlanFrontMatter {
        plan,
        state,
        coordinator,
        workers,
        at_once,
        answers,
        budget,
        machines,
        branch,
        base,
        session,
    })
}

fn apply_coordinator_field(
    key: &str,
    val: &str,
    line_no: usize,
    seen: &mut HashSet<String>,
    model: &mut Option<String>,
    effort: &mut Option<PlanEffort>,
) -> Result<(), PlanParseError> {
    if !seen.insert(key.to_owned()) {
        return Err(PlanParseError::new(
            line_no,
            format!("duplicate coordinator key `{key}`"),
        ));
    }
    match key {
        "model" => {
            let value = unquote(val);
            if value.is_empty() {
                return Err(PlanParseError::new(
                    line_no,
                    "`coordinator.model` cannot be empty",
                ));
            }
            *model = Some(value);
        }
        "effort" => {
            let value = unquote(val);
            *effort = Some(PlanEffort::parse(&value).ok_or_else(|| {
                PlanParseError::new(line_no, format!("invalid coordinator effort `{value}`"))
            })?);
        }
        other => {
            return Err(PlanParseError::new(
                line_no,
                format!("unknown coordinator key `{other}`"),
            ));
        }
    }
    Ok(())
}

fn apply_workers_field(
    key: &str,
    val: &str,
    line_no: usize,
    seen: &mut HashSet<String>,
    models: &mut Option<Vec<String>>,
    effort: &mut Option<PlanEffort>,
) -> Result<(), PlanParseError> {
    if !seen.insert(key.to_owned()) {
        return Err(PlanParseError::new(
            line_no,
            format!("duplicate workers key `{key}`"),
        ));
    }
    match key {
        "models" => {
            let list = parse_inline_list(val, line_no, "workers.models")?;
            if list.is_empty() {
                return Err(PlanParseError::new(
                    line_no,
                    "`workers.models` must list at least one model pattern",
                ));
            }
            *models = Some(list);
        }
        "effort" => {
            let value = unquote(val);
            *effort = Some(PlanEffort::parse(&value).ok_or_else(|| {
                PlanParseError::new(line_no, format!("invalid workers effort `{value}`"))
            })?);
        }
        other => {
            return Err(PlanParseError::new(
                line_no,
                format!("unknown workers key `{other}`"),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Goal,
    Tasks,
    OpenQuestions,
    Decisions,
    Progress,
}

fn parse_body(
    lines: &[&str],
    start_idx: usize,
    front_matter: PlanFrontMatter,
) -> Result<Plan, PlanParseError> {
    let mut idx = start_idx;
    while idx < lines.len() && lines[idx].trim().is_empty() {
        idx += 1;
    }
    if idx >= lines.len() {
        return Err(PlanParseError::new(
            lines.len(),
            "missing `# <Title>` heading after front matter",
        ));
    }
    let title_line = lines[idx].trim();
    let Some(raw_title) = title_line.strip_prefix("# ") else {
        return Err(PlanParseError::new(
            idx + 1,
            "expected `# <Title>` heading after front matter",
        ));
    };
    let title = raw_title.trim().to_owned();
    if title.is_empty() {
        return Err(PlanParseError::new(idx + 1, "plan title cannot be empty"));
    }
    idx += 1;

    let mut seen_sections = HashSet::new();
    let mut section: Option<Section> = None;
    let mut goal_lines: Vec<String> = Vec::new();
    let mut goal_heading_line: Option<usize> = None;
    let mut groups: Vec<PlanGroup> = Vec::new();
    let mut group_lines: Vec<usize> = Vec::new();
    let mut seen_groups: HashSet<char> = HashSet::new();
    let mut seen_task_numbers: HashSet<u32> = HashSet::new();
    let mut open_questions: Vec<OpenQuestion> = Vec::new();
    let mut question_lines: Vec<usize> = Vec::new();
    let mut seen_question_numbers: HashSet<u32> = HashSet::new();
    let mut decisions: Vec<Decision> = Vec::new();
    let mut progress: Vec<ProgressNote> = Vec::new();

    while idx < lines.len() {
        let line_no = idx + 1;
        let raw = lines[idx];
        let trimmed = raw.trim();

        if let Some(heading) = raw.strip_prefix("## ") {
            let name = heading.trim();
            let next = match name {
                "Goal" => Section::Goal,
                "Tasks" => Section::Tasks,
                "Open questions" => Section::OpenQuestions,
                "Decisions" => Section::Decisions,
                "Progress" => Section::Progress,
                other => {
                    return Err(PlanParseError::new(
                        line_no,
                        format!(
                            "unknown section `## {other}`; expected Goal, Tasks, Open questions, Decisions, or Progress"
                        ),
                    ));
                }
            };
            if !seen_sections.insert(next) {
                return Err(PlanParseError::new(
                    line_no,
                    format!("duplicate section `## {name}`"),
                ));
            }
            if next == Section::Goal {
                goal_heading_line = Some(line_no);
            }
            section = Some(next);
            idx += 1;
            continue;
        }

        match section {
            None => {
                if !trimmed.is_empty() {
                    return Err(PlanParseError::new(
                        line_no,
                        "expected a `## ` section heading after `# Title`",
                    ));
                }
            }
            Some(Section::Goal) => {
                goal_lines.push(raw.trim_end().to_owned());
            }
            Some(Section::Tasks) => {
                if trimmed.is_empty() {
                    idx += 1;
                    continue;
                }
                if let Some(rest) = raw.strip_prefix("### ") {
                    let (letter, starts_when) = parse_group_heading(rest, line_no)?;
                    if !seen_groups.insert(letter) {
                        return Err(PlanParseError::new(
                            line_no,
                            format!("duplicate group `{letter}`"),
                        ));
                    }
                    groups.push(PlanGroup {
                        letter,
                        starts_when,
                        tasks: Vec::new(),
                    });
                    group_lines.push(line_no);
                } else if raw.starts_with("- [") {
                    let Some(group) = groups.last_mut() else {
                        return Err(PlanParseError::new(
                            line_no,
                            "task line must appear under a `### <Letter>` group heading",
                        ));
                    };
                    let task = parse_task_line(raw, line_no)?;
                    if !seen_task_numbers.insert(task.number) {
                        return Err(PlanParseError::new(
                            line_no,
                            format!("duplicate task number {}", task.number),
                        ));
                    }
                    group.tasks.push(task);
                } else if raw.starts_with("  ") || raw.starts_with('\t') {
                    let Some(task) = groups.last_mut().and_then(|group| group.tasks.last_mut())
                    else {
                        return Err(PlanParseError::new(
                            line_no,
                            "indented task brief must follow a task line",
                        ));
                    };
                    let brief_line = raw
                        .strip_prefix("  ")
                        .or_else(|| raw.strip_prefix('\t'))
                        .unwrap_or(raw)
                        .trim_end()
                        .to_owned();
                    if super::model::eval_in(&brief_line).is_some_and(str::is_empty) {
                        return Err(PlanParseError::new(
                            line_no,
                            "`Eval:` needs a command, such as `Eval: cargo test lane`",
                        ));
                    }
                    task.brief.push(brief_line);
                } else {
                    return Err(PlanParseError::new(
                        line_no,
                        "expected `### <Letter> · <when>` group heading, `- [ ] <n> <title>` task line, or indented task brief",
                    ));
                }
            }
            Some(Section::OpenQuestions) => {
                if trimmed.is_empty() {
                    idx += 1;
                    continue;
                }
                if raw.starts_with("  ") || raw.starts_with('\t') {
                    let Some(question) = open_questions.last_mut() else {
                        return Err(PlanParseError::new(
                            line_no,
                            "indented option must follow a numbered question",
                        ));
                    };
                    if let Some((choice_no, choice_text)) = parse_numbered_item(trimmed) {
                        if choice_no == 0 {
                            return Err(PlanParseError::new(
                                line_no,
                                "question choice number must be at least 1",
                            ));
                        }
                        if choice_text.is_empty() {
                            return Err(PlanParseError::new(
                                line_no,
                                "question choice text cannot be empty",
                            ));
                        }
                        if question
                            .choices
                            .iter()
                            .any(|existing| existing.number == choice_no)
                        {
                            return Err(PlanParseError::new(
                                line_no,
                                format!("duplicate choice number {choice_no}"),
                            ));
                        }
                        question.choices.push(QuestionChoice {
                            number: choice_no,
                            text: choice_text.to_owned(),
                        });
                    } else if question.choices.is_empty() {
                        question.question.push(' ');
                        question.question.push_str(trimmed);
                    } else {
                        return Err(PlanParseError::new(
                            line_no,
                            "expected numbered choice `<n>. <text>` under open question",
                        ));
                    }
                } else if let Some((q_no, q_text)) = parse_numbered_item(trimmed) {
                    if q_no == 0 {
                        return Err(PlanParseError::new(
                            line_no,
                            "open question number must be at least 1",
                        ));
                    }
                    if q_text.is_empty() {
                        return Err(PlanParseError::new(
                            line_no,
                            "open question text cannot be empty",
                        ));
                    }
                    if !seen_question_numbers.insert(q_no) {
                        return Err(PlanParseError::new(
                            line_no,
                            format!("duplicate open question number {q_no}"),
                        ));
                    }
                    open_questions.push(OpenQuestion {
                        number: q_no,
                        question: q_text.to_owned(),
                        choices: Vec::new(),
                    });
                    question_lines.push(line_no);
                } else {
                    return Err(PlanParseError::new(
                        line_no,
                        "expected numbered question `<n>. <question>` under `## Open questions`",
                    ));
                }
            }
            Some(Section::Decisions) => {
                if trimmed.is_empty() {
                    idx += 1;
                    continue;
                }
                let Some(body) = raw.strip_prefix("- ") else {
                    return Err(PlanParseError::new(
                        line_no,
                        "expected `- <decision>` bullet under `## Decisions`",
                    ));
                };
                let body = body.trim();
                if body.is_empty() {
                    return Err(PlanParseError::new(
                        line_no,
                        "decision text cannot be empty",
                    ));
                }
                decisions.push(parse_decision(body));
            }
            Some(Section::Progress) => {
                if trimmed.is_empty() {
                    idx += 1;
                    continue;
                }
                // An indented line under a note is one of its reasons.
                if raw.starts_with("  ")
                    && let Some(note) = progress.last_mut()
                {
                    note.body.push(trimmed.to_owned());
                    idx += 1;
                    continue;
                }
                let Some(body) = raw.strip_prefix("- ") else {
                    return Err(PlanParseError::new(
                        line_no,
                        "expected `- <progress note>` bullet under `## Progress`",
                    ));
                };
                progress.push(parse_progress_note(body.trim(), line_no)?);
            }
        }
        idx += 1;
    }

    let last_line = lines.len();
    let goal = trim_blank_edges(&goal_lines).join("\n");
    if !seen_sections.contains(&Section::Goal) {
        return Err(PlanParseError::new(
            last_line,
            "missing required `## Goal` section",
        ));
    }
    if goal.is_empty() {
        return Err(PlanParseError::new(
            goal_heading_line.unwrap_or(last_line),
            "`## Goal` section cannot be empty",
        ));
    }
    if !seen_sections.contains(&Section::Tasks) {
        return Err(PlanParseError::new(
            last_line,
            "missing required `## Tasks` section",
        ));
    }
    if groups.is_empty() {
        return Err(PlanParseError::new(
            last_line,
            "`## Tasks` must define at least one group",
        ));
    }
    for (group, &group_line) in groups.iter().zip(&group_lines) {
        if group.tasks.is_empty() {
            return Err(PlanParseError::new(
                group_line,
                format!("group `{}` has no tasks", group.letter),
            ));
        }
    }
    for (question, &q_line) in open_questions.iter().zip(&question_lines) {
        if question.choices.len() < 2 {
            return Err(PlanParseError::new(
                q_line,
                format!(
                    "open question {} must have at least two numbered choices",
                    question.number
                ),
            ));
        }
    }

    Ok(Plan {
        front_matter,
        title,
        goal,
        groups,
        open_questions,
        decisions,
        progress,
    })
}

fn parse_group_heading(rest: &str, line_no: usize) -> Result<(char, String), PlanParseError> {
    let trimmed = rest.trim();
    let mut chars = trimmed.chars();
    let Some(letter) = chars.next() else {
        return Err(PlanParseError::new(
            line_no,
            "group heading must start with a single uppercase letter (A-Z)",
        ));
    };
    if !letter.is_ascii_uppercase() {
        return Err(PlanParseError::new(
            line_no,
            format!("group heading must start with a single uppercase letter, got `{trimmed}`"),
        ));
    }
    let after = chars.as_str();
    if !after.starts_with(char::is_whitespace) {
        return Err(PlanParseError::new(
            line_no,
            format!(
                "group heading must use a single letter followed by a description, got `{trimmed}`"
            ),
        ));
    }
    let mut desc = after.trim();
    if let Some(stripped) = desc
        .strip_prefix('·')
        .or_else(|| desc.strip_prefix('—'))
        .or_else(|| desc.strip_prefix('-'))
    {
        desc = stripped.trim();
    }
    if desc.is_empty() {
        return Err(PlanParseError::new(
            line_no,
            format!("group `{letter}` must say when it starts"),
        ));
    }
    Ok((letter, desc.to_owned()))
}

fn parse_task_line(raw: &str, line_no: usize) -> Result<PlanTask, PlanParseError> {
    let Some(after_open) = raw.strip_prefix("- [") else {
        return Err(PlanParseError::new(
            line_no,
            "expected task line `- [ ] <n> <title>`",
        ));
    };
    let mut chars = after_open.chars();
    let Some(mark) = chars.next() else {
        return Err(PlanParseError::new(line_no, "incomplete task checkbox"));
    };
    let Some(status) = TaskStatus::from_mark(mark) else {
        return Err(PlanParseError::new(
            line_no,
            format!("invalid task mark `[{mark}]`; expected `[ ]`, `[x]`, or `[-]`"),
        ));
    };
    let Some(rest) = chars.as_str().strip_prefix("] ") else {
        return Err(PlanParseError::new(
            line_no,
            "expected `] ` after task mark",
        ));
    };
    let rest = rest.trim();
    let Some((num_str, title_str)) = rest.split_once(char::is_whitespace) else {
        return Err(PlanParseError::new(
            line_no,
            "task line must include `<n> <title>`",
        ));
    };
    let number: u32 = num_str.parse().map_err(|_| {
        PlanParseError::new(
            line_no,
            format!("task number must be a positive integer, got `{num_str}`"),
        )
    })?;
    if number == 0 {
        return Err(PlanParseError::new(
            line_no,
            "task number must be at least 1",
        ));
    }
    let title = title_str.trim().to_owned();
    if title.is_empty() {
        return Err(PlanParseError::new(line_no, "task title cannot be empty"));
    }
    Ok(PlanTask {
        number,
        status,
        title,
        brief: Vec::new(),
    })
}

fn parse_numbered_item(text: &str) -> Option<(u32, &str)> {
    let (digits, rest) = text.split_once('.')?;
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let number = digits.parse().ok()?;
    Some((number, rest.trim()))
}

fn parse_decision(body: &str) -> Decision {
    let (time, after_time) = split_hhmm(body);
    if let Some((author, rest)) = after_time.split_once(':')
        && !author.trim().is_empty()
        && !author.contains('/')
        && author.split_whitespace().count() <= 3
    {
        Decision {
            time: time.map(str::to_owned),
            author: Some(author.trim().to_owned()),
            text: rest.trim().to_owned(),
        }
    } else {
        Decision {
            time: time.map(str::to_owned),
            author: None,
            text: after_time.trim().to_owned(),
        }
    }
}

fn parse_progress_note(body: &str, line_no: usize) -> Result<ProgressNote, PlanParseError> {
    if body.is_empty() {
        return Err(PlanParseError::new(
            line_no,
            "progress note cannot be empty",
        ));
    }
    let (time, after_time) = split_hhmm(body);
    let after_time = after_time.trim();
    for kind in ProgressKind::ALL {
        let verb = kind.as_str();
        if let Some(rest) = after_time.strip_prefix(verb)
            && (rest.is_empty() || rest.starts_with([' ', ':', '.']))
        {
            return Ok(ProgressNote {
                time: time.map(str::to_owned),
                kind,
                rest: rest.to_owned(),
                body: Vec::new(),
            });
        }
    }
    Err(PlanParseError::new(
        line_no,
        "progress note must start with Started, Taken, Learned, Asked, Moved, Failed, Checked, or Done",
    ))
}

fn split_hhmm(text: &str) -> (Option<&str>, &str) {
    let bytes = text.as_bytes();
    if bytes.len() >= 6
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[2] == b':'
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
        && bytes[5] == b' '
    {
        (Some(&text[..5]), text[6..].trim_start())
    } else {
        (None, text)
    }
}

fn trim_blank_edges(lines: &[String]) -> &[String] {
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(start, |idx| idx + 1);
    &lines[start..end]
}

fn leading_spaces(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count()
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_space = true;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_space => {
                return line[..idx].trim_end();
            }
            _ => {}
        }
        prev_space = ch.is_whitespace();
    }
    line.trim_end()
}

fn split_key_value(trimmed: &str, line_no: usize) -> Result<(&str, &str), PlanParseError> {
    let Some((key, val)) = trimmed.split_once(':') else {
        return Err(PlanParseError::new(
            line_no,
            format!("expected `key: value` in front matter, got `{trimmed}`"),
        ));
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(PlanParseError::new(
            line_no,
            "front-matter key cannot be empty",
        ));
    }
    Ok((key, val.trim()))
}

fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_inline_list(
    raw: &str,
    line_no: usize,
    field: &str,
) -> Result<Vec<String>, PlanParseError> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(PlanParseError::new(
            line_no,
            format!("`{field}` must be a list like `[a, b]`"),
        ));
    };
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for part in split_top_level(inner, ',') {
        let item = unquote(part);
        if item.is_empty() {
            return Err(PlanParseError::new(
                line_no,
                format!("empty entry in `{field}` list"),
            ));
        }
        items.push(item);
    }
    Ok(items)
}

fn parse_inline_map(raw: &str, line_no: usize) -> Result<Vec<(String, String)>, PlanParseError> {
    let inner = raw
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or_else(|| PlanParseError::new(line_no, "invalid inline mapping"))?;
    let mut entries = Vec::new();
    for part in split_top_level(inner, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (k, v) = split_key_value(part, line_no)?;
        entries.push((k.to_owned(), v.to_owned()));
    }
    Ok(entries)
}

fn split_top_level(input: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in input.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '[' | '{' if !in_single && !in_double => depth += 1,
            ']' | '}' if !in_single && !in_double => depth = depth.saturating_sub(1),
            c if c == delimiter && depth == 0 && !in_single && !in_double => {
                parts.push(&input[start..idx]);
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}
