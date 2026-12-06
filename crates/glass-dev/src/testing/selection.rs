//! Runner-specific argv for source test selectors, never shell commands.
use super::*;

pub(crate) fn supports_cursor(suite: &TestSuite) -> bool {
    matches!(
        suite.framework,
        TestFramework::Cargo | TestFramework::Pytest
    ) || node_runner(suite).is_some()
}
pub(super) fn node_runner(suite: &TestSuite) -> Option<&'static str> {
    if !matches!(
        suite.framework,
        TestFramework::Npm | TestFramework::Pnpm | TestFramework::Yarn
    ) {
        return None;
    }
    let package: serde_json::Value =
        serde_json::from_slice(&read_bounded_file(&suite.source, MAX_TEST_MANIFEST_BYTES).ok()?)
            .ok()?;
    match package["scripts"]["test"]
        .as_str()?
        .split_whitespace()
        .next()?
    {
        "jest" => Some("jest"),
        "vitest" => Some("vitest"),
        _ => None,
    }
}

pub(super) fn arguments(root: &Path, suite: &TestSuite, filter: &str) -> TestResult<Vec<String>> {
    let invalid = || {
        TestError::InvalidInput(
            "Test selection must match the suite runner and a project source file".into(),
        )
    };
    if filter.is_empty() || filter.len() > 1024 || filter.chars().any(char::is_control) {
        return Err(invalid());
    }
    if suite.framework == TestFramework::Cargo {
        if !filter
            .chars()
            .all(|ch| ch.is_alphanumeric() || ch == '_' || ch == ':')
        {
            return Err(invalid());
        }
        return Ok(vec!["--".into(), filter.into()]);
    }
    let (path, name) = filter.split_once("::").ok_or_else(invalid)?;
    let relative = Path::new(path);
    if path.is_empty()
        || path.starts_with('-')
        || relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(invalid());
    }
    let absolute = root.join(path).canonicalize()?;
    if !absolute.starts_with(root) || !absolute.is_file() || name.is_empty() {
        return Err(invalid());
    }
    if suite.framework == TestFramework::Pytest {
        if !path.ends_with(".py")
            || !name.split("::").all(|part| {
                !part.is_empty() && part.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
            })
        {
            return Err(invalid());
        }
        return Ok(vec!["--".into(), format!("./{path}::{name}")]);
    }
    if ![".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
    {
        return Err(invalid());
    }
    let runner = node_runner(suite).ok_or_else(invalid)?;
    regex::Regex::new(name).map_err(|_| invalid())?;
    let mut args = if suite.framework == TestFramework::Npm {
        vec!["--".into()]
    } else {
        vec![]
    };
    if runner == "jest" {
        args.extend([
            "--watch=false".into(),
            "--runInBand".into(),
            "--runTestsByPath".into(),
        ]);
    } else {
        args.push("--run".into());
    }
    args.extend([format!("--testNamePattern={name}"), format!("./{path}")]);
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_test_arguments_preserve_names_and_refuse_path_escape_or_unknown_runners() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("test-selectors").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("test_math.py"), "").unwrap();
        std::fs::write(root.join("math.test.ts"), "").unwrap();
        std::fs::write(root.join("package.json"), r#"{"scripts":{"test":"jest"}}"#).unwrap();
        let mut suite = TestSuite {
            id: "fixture".into(),
            name: "fixture".into(),
            framework: TestFramework::Pytest,
            program: "python3".into(),
            arguments: vec![],
            source: root.join("package.json"),
        };
        assert_eq!(
            arguments(&root, &suite, "test_math.py::TestMath::test_add").unwrap(),
            ["--", "./test_math.py::TestMath::test_add"]
        );
        assert!(arguments(&root, &suite, "../test_math.py::test_add").is_err());
        suite.framework = TestFramework::Npm;
        let args = arguments(&root, &suite, "math.test.ts::^literal \\$\\(touch NOPE\\)$").unwrap();
        assert_eq!(args.last().unwrap(), "./math.test.ts");
        assert!(args.iter().any(|arg| arg == "--runTestsByPath"));
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"vitest run"}}"#,
        )
        .unwrap();
        assert!(
            arguments(&root, &suite, "math.test.ts::^works$")
                .unwrap()
                .contains(&"--run".into())
        );
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"custom-runner"}}"#,
        )
        .unwrap();
        assert!(!supports_cursor(&suite));
        assert!(arguments(&root, &suite, "math.test.ts::^works$").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn selected_test_runners_execute_only_cursor_cases_when_fixtures_are_available() {
        let (Ok(python), Ok(modules)) = (
            std::env::var("GLASS_TEST_CURSOR_PYTHON"),
            std::env::var("GLASS_TEST_CURSOR_NODE_MODULES"),
        ) else {
            return;
        };
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("cursor-runners").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("pyproject.toml"), "[tool.pytest.ini_options]\n").unwrap();
        std::fs::write(root.join("test_math.py"), "import pytest\nclass TestMath:\n @pytest.mark.parametrize('x', [1, 2])\n def test_positive(self, x):\n  assert x > 0\n def test_other(self):\n  assert False, 'UNSELECTED_FAILURE'\n").unwrap();
        std::os::unix::fs::symlink(modules, root.join("node_modules")).unwrap();
        for runner in ["pytest", "jest", "vitest"] {
            let script = if runner == "vitest" {
                "vitest run"
            } else {
                "jest"
            };
            std::fs::write(
                root.join("package.json"),
                serde_json::json!({"scripts":{"test":script}}).to_string(),
            )
            .unwrap();
            let prefix = if runner == "vitest" {
                "import { describe, test, expect } from 'vitest';\n"
            } else {
                ""
            };
            std::fs::write(root.join("math.test.js"), format!("{prefix}describe('math', () => {{ test.each([1,2])('adds %s', x => expect(x).toBeGreaterThan(0)); test('other', () => {{ throw new Error('UNSELECTED_FAILURE'); }}); }});\n")).unwrap();
            let mut service = TestService::discover(&root).unwrap();
            let (suite, filter) = if runner == "pytest" {
                service
                    .register(TestSuite {
                        id: "pytest".into(),
                        name: "Python".into(),
                        framework: TestFramework::Pytest,
                        program: python.clone(),
                        arguments: vec!["-m".into(), "pytest".into()],
                        source: root.join("pyproject.toml"),
                    })
                    .unwrap();
                ("pytest", "test_math.py::TestMath::test_positive")
            } else {
                ("node", "math.test.js::^math(?: > | )adds .*$")
            };
            service
                .start_filtered(
                    runner,
                    suite,
                    "local",
                    1,
                    Some(Duration::from_secs(45)),
                    Some(filter),
                )
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(50);
            loop {
                if let Some(result) = service.poll().unwrap().into_iter().next() {
                    assert_eq!(
                        result.state,
                        TestRunState::Passed,
                        "{runner}: {}",
                        result.output
                    );
                    assert!(
                        result.output.contains("2 passed"),
                        "{runner}: {}",
                        result.output
                    );
                    assert!(
                        !result.output.contains("UNSELECTED_FAILURE"),
                        "{runner}: {}",
                        result.output
                    );
                    break;
                }
                assert!(Instant::now() < deadline, "{runner} did not finish");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
