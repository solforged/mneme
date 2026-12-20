use crate::model::{Priority, Task, TaskState};
use chrono::NaiveDate;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TaskEditError {
    #[error("line {line} is out of range (file has {total} lines)")]
    LineOutOfRange { line: usize, total: usize },
    #[error("line {line} changed on disk before edit; reload and try again")]
    LineChanged { line: usize },
    #[error("line {line} is not a Markdown checkbox task")]
    NotATask { line: usize },
}

/// Pure Markdown org-style task scanner.
///
/// Recognizes `- [ ]` / `* [ ]` / `- [x]` checkboxes outside fenced code blocks,
/// optional leading org keywords (`TODO`, `NEXT`, `WAITING`, `DONE`, `CANCELLED`),
/// `@due(YYYY-MM-DD)`, `@prio(A|B|C)` / `[#A]`, and `#tags`.
pub fn parse_tasks_from_str(rel_file: &str, content: &str) -> Vec<Task> {
    let mut tasks = Vec::new();
    let mut in_fence: Option<&'static str> = None;
    let mut current_section: Option<String> = None;
    let mut in_frontmatter = false;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim_start();

        if line_no == 1 && trimmed == "---" {
            in_frontmatter = true;
            continue;
        }
        if in_frontmatter {
            if trimmed == "---" {
                in_frontmatter = false;
            }
            continue;
        }

        if let Some(fence) = in_fence {
            if trimmed.starts_with(fence) {
                in_fence = None;
            }
            continue;
        } else if trimmed.starts_with("```") {
            in_fence = Some("```");
            continue;
        } else if trimmed.starts_with("~~~") {
            in_fence = Some("~~~");
            continue;
        }

        if let Some(heading) = parse_heading(trimmed) {
            current_section = Some(heading);
            continue;
        }

        if let Some(parsed) = parse_checkbox_line(raw_line) {
            tasks.push(Task {
                file: rel_file.to_owned(),
                line: line_no,
                section: current_section.clone(),
                state: parsed.state,
                priority: parsed.priority,
                due: parsed.due,
                tags: parsed.tags,
                text: parsed.text,
                raw_line: raw_line.to_owned(),
            });
        }
    }

    tasks
}

struct ParsedLine {
    state: TaskState,
    priority: Option<Priority>,
    due: Option<NaiveDate>,
    tags: Vec<String>,
    text: String,
}

fn parse_heading(trimmed: &str) -> Option<String> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = trimmed.get(hashes..)?;
    if !rest.starts_with(' ') {
        return None;
    }
    let title = rest.trim();
    if title.is_empty() {
        None
    } else {
        Some(title.to_owned())
    }
}

fn split_checkbox_prefix(raw_line: &str) -> Option<(&str, char, &str)> {
    let indent_len = raw_line.len() - raw_line.trim_start().len();
    let after_indent = &raw_line[indent_len..];
    let mut chars = after_indent.chars();
    let bullet = chars.next()?;
    if bullet != '-' && bullet != '*' {
        return None;
    }
    let rest_after_bullet = chars.as_str();
    let spaces_len = rest_after_bullet.len() - rest_after_bullet.trim_start_matches(' ').len();
    if spaces_len == 0 {
        return None;
    }
    let after_spaces = &rest_after_bullet[spaces_len..];
    let box_bytes = after_spaces.as_bytes();
    if box_bytes.len() < 4 || box_bytes[0] != b'[' || box_bytes[2] != b']' || box_bytes[3] != b' ' {
        return None;
    }
    let mark = box_bytes[1] as char;
    if mark != ' ' && mark != 'x' && mark != 'X' {
        return None;
    }
    let prefix_end = indent_len + bullet.len_utf8() + spaces_len;
    let body = &after_spaces[4..];
    Some((&raw_line[..prefix_end], mark, body))
}

fn split_org_keyword(body: &str) -> (Option<TaskState>, &str) {
    let trimmed = body.trim_start();
    for (kw, state) in [
        ("NEXT", TaskState::Next),
        ("TODO", TaskState::Todo),
        ("WAITING", TaskState::Waiting),
        ("DONE", TaskState::Done),
        ("CANCELLED", TaskState::Cancelled),
        ("CANCELED", TaskState::Cancelled),
    ] {
        if let Some(rest) = trimmed.strip_prefix(kw) {
            if rest.is_empty() {
                return (Some(state), "");
            }
            if let Some(after_colon) = rest.strip_prefix(':') {
                if after_colon.starts_with(' ') || after_colon.is_empty() {
                    return (Some(state), after_colon.trim_start());
                }
            } else if rest.starts_with(' ') {
                return (Some(state), rest.trim_start());
            }
        }
    }
    (None, trimmed)
}

fn parse_checkbox_line(raw_line: &str) -> Option<ParsedLine> {
    let (_, mark, body) = split_checkbox_prefix(raw_line)?;
    let checked = mark == 'x' || mark == 'X';
    let (kw_state, after_kw) = split_org_keyword(body);

    let state = match (checked, kw_state) {
        (true, Some(TaskState::Cancelled)) => TaskState::Cancelled,
        (true, _) => TaskState::Done,
        (false, Some(s)) => s,
        (false, None) => TaskState::Todo,
    };

    let mut priority = None;
    let mut due = None;
    let mut tags = Vec::new();
    let mut kept_tokens = Vec::new();

    for token in after_kw.split_whitespace() {
        if let Some(date_str) = token
            .strip_prefix("@due(")
            .and_then(|s| s.strip_suffix(')'))
            && let Ok(parsed_date) = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        {
            due = Some(parsed_date);
            continue;
        }
        if let Some(p) = parse_priority_token(token) {
            priority = Some(p);
            continue;
        }
        if let Some(tag) = parse_tag_token(token) {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
            continue;
        }
        kept_tokens.push(token);
    }

    Some(ParsedLine {
        state,
        priority,
        due,
        tags,
        text: kept_tokens.join(" "),
    })
}

fn parse_priority_token(token: &str) -> Option<Priority> {
    match token {
        "@prio(A)" | "[#A]" => Some(Priority::A),
        "@prio(B)" | "[#B]" => Some(Priority::B),
        "@prio(C)" | "[#C]" => Some(Priority::C),
        _ => None,
    }
}

fn parse_tag_token(token: &str) -> Option<String> {
    let rest = token.strip_prefix('#')?;
    if rest.is_empty() {
        return None;
    }
    let first = rest.chars().next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if rest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '/')
    {
        Some(rest.to_ascii_lowercase())
    } else {
        None
    }
}

/// Surgically updates one Markdown checkbox line's state, preserving the rest of the file.
pub fn set_task_state_in_str(
    content: &str,
    line_1based: usize,
    expected_raw_line: &str,
    new_state: TaskState,
) -> Result<String, TaskEditError> {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();
    if line_1based == 0 || line_1based > lines.len() {
        return Err(TaskEditError::LineOutOfRange {
            line: line_1based,
            total: lines.len(),
        });
    }

    let current = &lines[line_1based - 1];
    if current != expected_raw_line {
        return Err(TaskEditError::LineChanged { line: line_1based });
    }

    let (prefix, _, body) =
        split_checkbox_prefix(current).ok_or(TaskEditError::NotATask { line: line_1based })?;
    let (had_kw, after_kw) = split_org_keyword(body);

    let mark = if new_state.is_open() { ' ' } else { 'x' };
    let new_kw: Option<&str> = match new_state {
        TaskState::Todo => {
            if had_kw.is_some() {
                Some("TODO")
            } else {
                None
            }
        }
        TaskState::Next => Some("NEXT"),
        TaskState::Waiting => Some("WAITING"),
        TaskState::Done => None,
        TaskState::Cancelled => Some("CANCELLED"),
    };

    let rebuilt = match new_kw {
        Some(kw) if !after_kw.is_empty() => format!("{prefix}[{mark}] {kw} {after_kw}"),
        Some(kw) => format!("{prefix}[{mark}] {kw}"),
        None => format!("{prefix}[{mark}] {after_kw}"),
    };

    lines[line_1based - 1] = rebuilt;
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_org_keywords_metadata_and_skips_code_fences() {
        let md = r#"---
type: investigation
status: draft
---

# Roadmap

## Stage 0

- [ ] NEXT Build mneme core @due(2026-12-25) [#A] #rust #srs
- [x] Ship initial wiki pages #wiki
  - [ ] WAITING Obsidian extension @prio(B) #obsidian

```markdown
- [ ] Not a real task inside a fence
```
"#;
        let tasks = parse_tasks_from_str("investigations/fp.md", md);
        assert_eq!(tasks.len(), 3);

        assert_eq!(tasks[0].state, TaskState::Next);
        assert_eq!(tasks[0].priority, Some(Priority::A));
        assert_eq!(
            tasks[0].due,
            Some(NaiveDate::from_ymd_opt(2026, 12, 25).unwrap())
        );
        assert_eq!(tasks[0].tags, vec!["rust", "srs"]);
        assert_eq!(tasks[0].text, "Build mneme core");
        assert_eq!(tasks[0].section.as_deref(), Some("Stage 0"));

        assert_eq!(tasks[1].state, TaskState::Done);
        assert_eq!(tasks[2].state, TaskState::Waiting);
        assert_eq!(tasks[2].priority, Some(Priority::B));
    }

    #[test]
    fn surgical_state_update_preserves_file_and_detects_drift() {
        let md = "# Tasks\n\n- [ ] NEXT Study Nix overlays @due(2026-12-24) #nix\n- [ ] Plain task\n";
        let tasks = parse_tasks_from_str("now.md", md);

        let updated =
            set_task_state_in_str(md, tasks[0].line, &tasks[0].raw_line, TaskState::Done).unwrap();
        assert!(updated.contains("- [x] Study Nix overlays @due(2026-12-24) #nix"));
        assert!(updated.contains("- [ ] Plain task"));

        let err = set_task_state_in_str(&updated, tasks[0].line, &tasks[0].raw_line, TaskState::Todo)
            .unwrap_err();
        assert_eq!(err, TaskEditError::LineChanged { line: 3 });
    }
}
