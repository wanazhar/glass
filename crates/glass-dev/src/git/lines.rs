//! Build an index patch from an explicit subset of changed diff rows.
use super::{GitError, GitResult, GitService, diff_fingerprint, git_hunks};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnnotatedLine {
    pub row: usize,
    pub text: String,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub changed: bool,
}

fn range_start(value: &str) -> Option<usize> {
    value.get(1..)?.split(',').next()?.parse().ok()
}

pub(crate) fn annotated_lines(hunk: &str) -> Vec<AnnotatedLine> {
    let mut source = hunk.split_inclusive('\n');
    let Some(header) = source.next() else {
        return Vec::new();
    };
    let fields: Vec<_> = header.split_whitespace().collect();
    let (Some(mut old_line), Some(mut new_line)) = (
        fields.get(1).and_then(|value| range_start(value)),
        fields.get(2).and_then(|value| range_start(value)),
    ) else {
        return Vec::new();
    };
    source
        .enumerate()
        .filter_map(|(index, line)| {
            let row = index + 1;
            let prefix = line.as_bytes().first().copied()?;
            let (old, new, changed) = match prefix {
                b'-' => {
                    let old = old_line;
                    old_line += 1;
                    (Some(old), None, true)
                }
                b'+' => {
                    let new = new_line;
                    new_line += 1;
                    (None, Some(new), true)
                }
                b' ' => {
                    let position = (old_line, new_line);
                    old_line += 1;
                    new_line += 1;
                    (Some(position.0), Some(position.1), false)
                }
                b'\\' => (None, None, false),
                _ => return None,
            };
            Some(AnnotatedLine {
                row,
                text: line.trim_end_matches('\n').to_owned(),
                old_line: old,
                new_line: new,
                changed,
            })
        })
        .collect()
}

pub(crate) fn changed_lines(hunk: &str) -> Vec<(usize, String)> {
    hunk.split_inclusive('\n')
        .enumerate()
        .skip(1)
        .filter(|(_, line)| line.starts_with(['+', '-']))
        .map(|(row, line)| (row, line.trim_end_matches('\n').to_owned()))
        .collect()
}
fn partial_patch(diff: &str, index: usize, selected: &[usize], reverse: bool) -> GitResult<String> {
    let invalid = |message: &str| GitError::InvalidInput(message.into());
    let hunks = git_hunks(diff);
    let range = hunks
        .get(index)
        .ok_or_else(|| invalid("Select a tracked text hunk"))?;
    let hunk = &diff[range.clone()];
    let rows = changed_lines(hunk);
    let selected: BTreeSet<_> = selected.iter().copied().collect();
    if selected.is_empty()
        || selected.len() > 8192
        || selected
            .iter()
            .any(|row| !rows.iter().any(|(number, _)| number == row))
    {
        return Err(invalid(
            "Select one or more changed lines from the reviewed hunk",
        ));
    }
    let mut source = hunk.split_inclusive('\n');
    let header = source
        .next()
        .ok_or_else(|| invalid("Missing hunk header"))?;
    let fields: Vec<_> = header.split_whitespace().collect();
    let parse = |value: &str| -> Option<(usize, usize)> {
        let mut parts = value.get(1..)?.split(',');
        Some((
            parts.next()?.parse().ok()?,
            parts.next().map_or(Some(1), |v| v.parse().ok())?,
        ))
    };
    let (start, count) = parse(
        fields
            .get(if reverse { 2 } else { 1 })
            .ok_or_else(|| invalid("Invalid hunk coordinates"))?,
    )
    .ok_or_else(|| invalid("Invalid hunk coordinates"))?;
    let anchor = start + usize::from(count == 0);
    let mut body = String::new();
    let (mut old_count, mut new_count) = (0, 0);
    let mut kept = false;
    for (index, line) in source.enumerate() {
        let row = index + 1;
        let prefix = match line.as_bytes().first() {
            Some(b' ') => Some(' '),
            Some(b'-') if reverse => selected.contains(&row).then_some('+'),
            Some(b'+') if reverse => Some(if selected.contains(&row) { '-' } else { ' ' }),
            Some(b'-') => Some(if selected.contains(&row) { '-' } else { ' ' }),
            Some(b'+') => selected.contains(&row).then_some('+'),
            Some(b'\\') => {
                if kept {
                    body.push_str(line);
                }
                continue;
            }
            _ => return Err(invalid("Unsupported diff row")),
        };
        kept = prefix.is_some();
        if let Some(prefix) = prefix {
            old_count += usize::from(prefix != '+');
            new_count += usize::from(prefix != '-');
            body.push(prefix);
            body.push_str(&line[1..]);
        }
    }
    let old_start = anchor.saturating_sub(usize::from(old_count == 0));
    let new_start = anchor.saturating_sub(usize::from(new_count == 0));
    Ok(format!(
        "{}@@ -{old_start},{old_count} +{new_start},{new_count} @@\n{body}",
        &diff[..hunks[0].start]
    ))
}
impl GitService {
    pub(crate) fn apply_lines(
        &self,
        path: &str,
        staged: bool,
        index: usize,
        selected: &[usize],
        fingerprint: &str,
    ) -> GitResult<()> {
        let diff = self.diff(staged, Some(path))?;
        if diff_fingerprint(&diff) != fingerprint {
            return Err(GitError::InvalidInput(
                "Diff changed. Reload it before applying lines.".into(),
            ));
        }
        let patch = partial_patch(&diff, index, selected, staged)?;
        let mut command = super::git_command(&self.root);
        command.args(super::git_safety_overrides("apply"));
        command.args(["-c", "apply.ignoreWhitespace=false"]);
        super::run_git_with_input(
            command,
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            self.timeout,
            "apply index lines",
            Some(patch),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn repo() -> (std::path::PathBuf, GitService) {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("index-lines").unwrap());
        std::fs::create_dir(&root).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.invalid"],
        ] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let service = GitService::open(&root).unwrap();
        (root, service)
    }
    #[test]
    fn annotated_lines_expose_context_and_duplicate_source_locations() {
        let hunk = "@@ -1,6 +1,6 @@\n one\n-two\n+TWO\n middle\n-two\n+TWO\n end\n";
        let rows = annotated_lines(hunk);
        assert_eq!(rows.len(), 7);
        assert!(!rows[0].changed);
        assert_eq!((rows[0].old_line, rows[0].new_line), (Some(1), Some(1)));
        let duplicates: Vec<_> = rows
            .iter()
            .filter(|row| row.text == "-two")
            .map(|row| row.old_line)
            .collect();
        assert_eq!(duplicates, vec![Some(2), Some(4)]);
        let additions: Vec<_> = rows
            .iter()
            .filter(|row| row.text == "+TWO")
            .map(|row| row.new_line)
            .collect();
        assert_eq!(additions, vec![Some(2), Some(4)]);
    }

    #[test]
    fn lines_stage_unstage_replacements_preserve_index_and_reject_stale() {
        let (root, git) = repo();
        std::fs::write(root.join("a"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(root.join("b"), "base\n").unwrap();
        git.stage(&["a".into(), "b".into()]).unwrap();
        git.commit("base").unwrap();
        std::fs::write(root.join("b"), "staged\n").unwrap();
        git.stage(&["b".into()]).unwrap();
        std::fs::write(root.join("a"), "ONE\ntwo\nTHREE\nfour\n").unwrap();
        let diff = git.diff(false, Some("a")).unwrap();
        let rows = changed_lines(&diff[git_hunks(&diff)[0].clone()]);
        let selected: Vec<_> = rows
            .iter()
            .filter(|(_, text)| matches!(text.as_str(), "-one" | "+ONE"))
            .map(|(row, _)| *row)
            .collect();
        git.apply_lines("a", false, 0, &selected, &diff_fingerprint(&diff))
            .unwrap();
        assert!(git.diff(true, Some("a")).unwrap().contains("+ONE"));
        assert!(!git.diff(true, Some("a")).unwrap().contains("+THREE"));
        assert!(git.diff(false, Some("a")).unwrap().contains("+THREE"));
        assert!(
            git.apply_lines("a", false, 0, &selected, &diff_fingerprint(&diff))
                .is_err()
        );
        let staged = git.diff(true, Some("a")).unwrap();
        let rows = changed_lines(&staged[git_hunks(&staged)[0].clone()]);
        let selected: Vec<_> = rows.iter().map(|(row, _)| *row).collect();
        git.apply_lines("a", true, 0, &selected, &diff_fingerprint(&staged))
            .unwrap();
        assert!(git.diff(true, Some("a")).unwrap().is_empty());
        assert!(git.diff(true, Some("b")).unwrap().contains("+staged"));
        assert_eq!(
            std::fs::read_to_string(root.join("a")).unwrap(),
            "ONE\ntwo\nTHREE\nfour\n"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn lines_handle_addition_only_selection_crlf_and_no_final_newline() {
        let (root, git) = repo();
        std::fs::write(root.join("a"), "old\r\nlast").unwrap();
        git.stage(&["a".into()]).unwrap();
        git.commit("base").unwrap();
        std::fs::write(root.join("a"), "new\r\nlast").unwrap();
        let diff = git.diff(false, Some("a")).unwrap();
        let rows = changed_lines(&diff[git_hunks(&diff)[0].clone()]);
        let row = rows
            .iter()
            .find(|(_, text)| text.starts_with('+'))
            .unwrap()
            .0;
        git.apply_lines("a", false, 0, &[row], &diff_fingerprint(&diff))
            .unwrap();
        assert_eq!(
            git.run(&["show", ":a"], "inspect index").unwrap().stdout,
            "old\r\nnew\r\nlast"
        );
        let staged = git.diff(true, Some("a")).unwrap();
        let rows = changed_lines(&staged[git_hunks(&staged)[0].clone()]);
        git.apply_lines("a", true, 0, &[rows[0].0], &diff_fingerprint(&staged))
            .unwrap();
        assert!(git.diff(true, Some("a")).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
