use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use crate::{
    development::LanguageDiagnostic,
    testing::{TestCaseState, TestRun, TestRunState},
};

const MAX_PROBLEMS: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub label: &'static str,
    pub message: String,
    pub location: Option<(String, u32)>,
    pub suite: Option<String>,
    pub test_filter: Option<String>,
}

#[derive(Default)]
pub(super) struct ProblemsView {
    pub open: bool,
    pub rows: Vec<Problem>,
    pub selection: usize,
}

impl ProblemsView {
    pub fn update(&mut self, rows: &[Problem]) {
        let current = self.rows.get(self.selection);
        self.selection = current
            .and_then(|old| rows.iter().position(|row| row == old))
            .unwrap_or_else(|| self.selection.min(rows.len().saturating_sub(1)));
        self.rows.clear();
        self.rows.extend_from_slice(rows);
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.selection = self
            .selection
            .saturating_add_signed(delta)
            .min(self.rows.len().saturating_sub(1));
    }
}

pub(super) fn project_problems(
    root: &Path,
    diagnostics: &BTreeMap<String, Vec<LanguageDiagnostic>>,
    test_runs: &[&TestRun],
) -> Vec<Problem> {
    let mut rows = Vec::new();
    let mut suites = BTreeSet::new();
    let mut full_suites = BTreeSet::new();
    for run in test_runs {
        if full_suites.contains(&run.suite_id) || !suites.insert((&run.suite_id, &run.test_filter))
        {
            continue;
        }
        if run.test_filter.is_none() {
            full_suites.insert(&run.suite_id);
        }
        if !matches!(run.state, TestRunState::Failed | TestRunState::TimedOut) {
            continue;
        }
        let mut failure_rows = Vec::new();
        let mut errors = Vec::new();
        let mut compiler_message = None;
        let output: Vec<_> = run.output.lines().rev().take(512).collect();
        for line in output.into_iter().rev() {
            let line = line.trim();
            if line.starts_with("error:") || line.starts_with("error[") {
                compiler_message = Some(line);
            } else if let Some(address) = line.strip_prefix("--> ")
                && let Some(message) = compiler_message.take()
                && let Some(location) = location(root, address)
            {
                errors.push(Problem {
                    label: "Build error",
                    message: clean(message),
                    location: Some(location),
                    suite: Some(run.suite_id.clone()),
                    test_filter: run.test_filter.clone(),
                });
            }
            if let Some((thread, panic_at)) = line
                .strip_prefix("thread '")
                .and_then(|line| line.split_once("'"))
                && let Some((_, address)) = panic_at.split_once("panicked at ")
                && let Some(location) = location(root, address)
            {
                failure_rows.push((thread, location));
            }
        }
        let start = rows.len();
        rows.extend(errors.into_iter().take(20));
        rows.extend(
            run.cases
                .iter()
                .filter(|case| case.state == TestCaseState::Failed)
                .take(20)
                .map(|case| Problem {
                    label: "Test failure",
                    message: clean(&case.name),
                    location: failure_rows
                        .iter()
                        .find(|(thread, _)| *thread == case.name)
                        .map(|(_, location)| location.clone()),
                    suite: Some(run.suite_id.clone()),
                    test_filter: run.test_filter.clone(),
                }),
        );
        if rows.len() == start {
            rows.push(Problem {
                label: "Test run",
                message: format!("{} · {}", run.suite_id, run.state.label()),
                location: None,
                suite: Some(run.suite_id.clone()),
                test_filter: run.test_filter.clone(),
            });
        }
        if rows.len() >= MAX_PROBLEMS / 2 {
            break;
        }
    }
    for severity in [1, 2, 3] {
        rows.extend(
            diagnostics
                .values()
                .flatten()
                .filter(|diagnostic| diagnostic.severity.unwrap_or(3).min(3) == severity)
                .take(MAX_PROBLEMS.saturating_sub(rows.len()))
                .map(|diagnostic| Problem {
                    label: match severity {
                        1 => "Error",
                        2 => "Warning",
                        _ => "Info",
                    },
                    message: clean(&diagnostic.message),
                    location: Some((
                        diagnostic.path.clone(),
                        diagnostic.start.line.saturating_add(1),
                    )),
                    suite: None,
                    test_filter: None,
                }),
        );
    }
    rows
}

fn clean(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(240)
        .collect()
}

fn location(root: &Path, address: &str) -> Option<(String, u32)> {
    let mut parts = address.trim_end_matches(':').rsplitn(3, ':');
    parts.next()?.parse::<u32>().ok()?;
    let line = parts.next()?.parse::<u32>().ok()?.max(1);
    let path = Path::new(parts.next()?);
    let path = if path.is_absolute() {
        path.strip_prefix(root).ok()?
    } else {
        path
    };
    Some((path.to_str()?.to_owned(), line))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completed(state: TestRunState, output: &str) -> TestRun {
        TestRun {
            id: "test-run".into(),
            suite_id: "cargo".into(),
            test_filter: None,
            actor_id: "local".into(),
            workspace_revision: 1,
            started_at_ms: 0,
            duration_ms: Some(1),
            state,
            exit_code: Some(i32::from(state != TestRunState::Passed)),
            output: output.into(),
            output_truncated: false,
            cases: Vec::new(),
        }
    }

    #[test]
    fn problems_project_source_locations_and_clear_old_suite_failures() {
        let root = Path::new("/project");
        let position = crate::development::DiagnosticPosition {
            line: 3,
            character: 1,
        };
        let diagnostics = BTreeMap::from([(
            "src/lib.rs".into(),
            vec![LanguageDiagnostic {
                path: "src/lib.rs".into(),
                start: position.clone(),
                end: position,
                severity: Some(2),
                code: None,
                source: None,
                message: "unused binding".into(),
            }],
        )]);
        let failed = completed(
            TestRunState::Failed,
            "error[E0425]: missing binding\n --> src/lib.rs:3:5\n",
        );
        let rows = project_problems(root, &diagnostics, &[&failed]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "Build error");
        assert_eq!(rows[0].location, Some(("src/lib.rs".into(), 3)));
        assert_eq!(rows[0].suite.as_deref(), Some("cargo"));
        assert_eq!(rows[1].location, Some(("src/lib.rs".into(), 4)));
        let passed = completed(TestRunState::Passed, "");
        assert_eq!(
            project_problems(root, &diagnostics, &[&passed, &failed]),
            [rows[1].clone()]
        );
    }
}
