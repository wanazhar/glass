//! Bounded, cancellable case collection and exact runner selectors.
use super::*;
#[cfg(test)]
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
#[derive(Clone, Debug)]
pub(crate) struct Case {
    pub label: String,
    pub filter: String,
    pub path: Option<String>,
    pub line: u32,
    pub hash: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Catalog {
    pub cases: Vec<Case>,
    pub truncated: bool,
    pub command: String,
}
fn confined(root: &Path, path: &str) -> Result<String, String> {
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let canonical = absolute.canonicalize().map_err(|e| e.to_string())?;
    if !canonical.starts_with(root) || !canonical.is_file() {
        return Err("Collected test path is outside the project".into());
    }
    canonical
        .strip_prefix(root)
        .map_err(|e| e.to_string())
        .map(|p| p.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"))
}
fn source(root: &Path, path: &str, name: &str) -> Result<(String, u32), String> {
    let bytes = read_bounded_file(&root.join(path), 2 * 1024 * 1024).map_err(|e| e.to_string())?;
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    let pattern = regex::Regex::new(&format!(
        r"\b(?:fn|def|function)\s+{}\b",
        regex::escape(name)
    ))
    .map_err(|e| e.to_string())?;
    let line = pattern.find(text).map_or(0, |m| {
        text[..m.start()].bytes().filter(|b| *b == b'\n').count() as u32 + 1
    });
    Ok((crate::git::diff_fingerprint(text), line))
}
fn node_command(root: &Path, suite: &TestSuite) -> Result<(String, Vec<String>), String> {
    let runner = selection::node_runner(suite)
        .ok_or("Case collection supports Cargo, pytest, Jest and Vitest")?;
    let package: serde_json::Value = serde_json::from_slice(
        &read_bounded_file(&suite.source, MAX_TEST_MANIFEST_BYTES).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let tokens: Vec<_> = package["scripts"]["test"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    if tokens
        .iter()
        .any(|t| t.chars().any(|c| "|&;><$`\"'".contains(c)))
    {
        return Err("Collect tests from a direct Jest/Vitest script with literal arguments; shell wrappers remain runnable as suites".into());
    }
    let binary = root.join("node_modules/.bin").join(if cfg!(windows) {
        format!("{runner}.cmd")
    } else {
        runner.into()
    });
    if !binary.is_file() {
        return Err(format!(
            "Install project dependencies before collecting {runner} tests"
        ));
    }
    let mut args = if runner == "vitest" {
        vec!["list".into(), "--json".into()]
    } else {
        vec![
            "--listTests".into(),
            "--json".into(),
            "--watch=false".into(),
        ]
    };
    args.extend(
        tokens
            .into_iter()
            .skip(1)
            .filter(|s| !matches!(*s, "run" | "watch" | "--watch"))
            .map(str::to_owned),
    );
    Ok((binary.to_string_lossy().into_owned(), args))
}
fn command(root: &Path, suite: &TestSuite) -> Result<(String, Vec<String>), String> {
    let mut args = suite.arguments.clone();
    match suite.framework {
        TestFramework::Cargo=>args.extend(["--".into(),"--list".into()]),
        TestFramework::Pytest=>args.extend(["--collect-only".into(),"-q".into(),"--color=no".into()]),
        TestFramework::Npm|TestFramework::Pnpm|TestFramework::Yarn=>return node_command(root,suite),
        _=>return Err("This runner supports suite execution; individual collection supports Cargo, pytest, Jest and Vitest".into()),
    }
    Ok((suite.program.clone(), args))
}
fn stop(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
pub(crate) fn collect(
    root: &Path,
    suite: &TestSuite,
    paths: &[String],
    cancel: &AtomicBool,
) -> Result<Catalog, String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let (program, args) = command(&root, suite)?;
    let rendered = format!("{} {}", program, args.join(" "));
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let stdout = read_output(child.stdout.take().unwrap());
    let stderr = read_output(child.stderr.take().unwrap());
    let start = Instant::now();
    let status = loop {
        if cancel.load(Ordering::Acquire) || start.elapsed() > Duration::from_secs(120) {
            stop(&mut child);
            join_reader(Some(stdout));
            join_reader(Some(stderr));
            return Err("Test collection cancelled or exceeded 120 seconds".into());
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let (out, truncated) = join_output(Some(stdout)).map_err(|e| e.to_string())?;
    let (error, _) = join_output(Some(stderr)).map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!(
            "Collection failed: {}",
            String::from_utf8_lossy(&error)
                .chars()
                .take(2048)
                .collect::<String>()
        ));
    }
    if truncated {
        return Err("Test collection output exceeds 2 MiB; narrow the suite".into());
    }
    let text = String::from_utf8(out).map_err(|e| e.to_string())?;
    let mut cases = Vec::new();
    match suite.framework {
        TestFramework::Cargo => {
            let mut index: BTreeMap<String, Vec<(String, String, u32)>> = BTreeMap::new();
            let pattern = regex::Regex::new(r"(?m)\bfn\s+([A-Za-z_][A-Za-z_0-9]*)\s*\(").unwrap();
            let mut bytes = 0;
            for path in paths.iter().filter(|p| p.ends_with(".rs")).take(512) {
                let Ok(data) = read_bounded_file(&root.join(path), 2 * 1024 * 1024) else {
                    continue;
                };
                bytes += data.len();
                if bytes > 16 * 1024 * 1024 {
                    break;
                }
                let Ok(source) = String::from_utf8(data) else {
                    continue;
                };
                let hash = crate::git::diff_fingerprint(&source);
                for capture in pattern.captures_iter(&source) {
                    let m = capture.get(1).unwrap();
                    index.entry(m.as_str().into()).or_default().push((
                        path.clone(),
                        hash.clone(),
                        source[..m.start()].bytes().filter(|b| *b == b'\n').count() as u32 + 1,
                    ));
                }
            }
            for name in text
                .lines()
                .filter_map(|s| s.strip_suffix(": test"))
                .take(4097)
            {
                if name.is_empty() || name.len() > 1024 || name.chars().any(char::is_control) {
                    continue;
                }
                let location = index
                    .get(name.rsplit("::").next().unwrap_or(name))
                    .filter(|v| v.len() == 1)
                    .and_then(|v| v.first());
                cases.push(Case {
                    label: name.into(),
                    filter: name.into(),
                    path: location.map(|v| v.0.clone()),
                    hash: location.map(|v| v.1.clone()),
                    line: location.map_or(1, |v| v.2),
                });
            }
        }
        TestFramework::Pytest => {
            for id in text
                .lines()
                .map(str::trim)
                .filter(|s| s.contains("::"))
                .take(4097)
            {
                let (path, name) = id.split_once("::").unwrap();
                if !path.ends_with(".py") || id.len() > 1024 || id.chars().any(char::is_control) {
                    continue;
                }
                let path = confined(&root, path)?;
                let simple = name
                    .rsplit("::")
                    .next()
                    .unwrap_or(name)
                    .split('[')
                    .next()
                    .unwrap_or(name);
                let (hash, line) = source(&root, &path, simple)?;
                cases.push(Case {
                    label: name.into(),
                    filter: format!("{path}::{name}"),
                    path: Some(path),
                    hash: Some(hash),
                    line,
                });
            }
        }
        _ => {
            let value: serde_json::Value =
                serde_json::from_str(&text).map_err(|e| format!("Runner must return JSON: {e}"))?;
            let rows = value
                .as_array()
                .ok_or("Test collector must return a JSON array")?;
            let runner = selection::node_runner(suite).unwrap_or("");
            let mut files: BTreeMap<String, (String, Vec<(String, u32)>)> = BTreeMap::new();
            let mut indexed_bytes = 0usize;
            for row in rows.iter().take(4097) {
                if cases.len() > 4096 {
                    break;
                }
                let raw = if runner == "vitest" {
                    row["file"].as_str()
                } else {
                    row.as_str()
                }
                .ok_or("Collected test file missing")?;
                let path = confined(&root, raw)?;
                if !files.contains_key(&path) {
                    if files.len() >= 512 {
                        return Err("Test source index exceeds 512 files; narrow the suite".into());
                    }
                    let bytes = read_bounded_file(&root.join(&path), 2 * 1024 * 1024)
                        .map_err(|e| e.to_string())?;
                    indexed_bytes += bytes.len();
                    if indexed_bytes > 16 * 1024 * 1024 {
                        return Err("Test source index exceeds 16 MiB; narrow the suite".into());
                    }
                    let source = String::from_utf8(bytes).map_err(|e| e.to_string())?;
                    files.insert(
                        path.clone(),
                        (
                            crate::git::diff_fingerprint(&source),
                            super::test_cursor::cases(&path, &source),
                        ),
                    );
                }
                let (hash, index) = &files[&path];
                if runner == "vitest" {
                    let name = row["name"].as_str().ok_or("Vitest test name missing")?;
                    if name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
                        continue;
                    }
                    let expression = format!(
                        "^{}$",
                        name.split(" > ")
                            .map(regex::escape)
                            .collect::<Vec<_>>()
                            .join("(?: > | )")
                    );
                    let filter = format!("{path}::{expression}");
                    let line = index
                        .iter()
                        .find(|(f, _)| *f == filter)
                        .map_or(0, |(_, line)| *line);
                    cases.push(Case {
                        label: name.into(),
                        filter,
                        path: Some(path),
                        hash: Some(hash.clone()),
                        line,
                    });
                } else {
                    for (filter, line) in index {
                        cases.push(Case {
                            label: filter
                                .split_once("::")
                                .map_or(filter.as_str(), |(_, n)| n)
                                .into(),
                            filter: filter.clone(),
                            path: Some(path.clone()),
                            hash: Some(hash.clone()),
                            line: *line,
                        });
                        if cases.len() > 4096 {
                            break;
                        }
                    }
                }
            }
        }
    }
    let truncated = cases.len() > 4096;
    cases.truncate(4096);
    cases.sort_by(|a, b| a.path.cmp(&b.path).then(a.label.cmp(&b.label)));
    cases.dedup_by(|a, b| a.filter == b.filter);
    Ok(Catalog {
        cases,
        truncated,
        command: rendered,
    })
}
pub(crate) fn run_arguments(
    root: &Path,
    suite: &TestSuite,
    case: &Case,
) -> Result<Vec<String>, String> {
    if case.filter.is_empty()
        || case.filter.len() > 1024
        || case.filter.chars().any(char::is_control)
    {
        return Err("Invalid collected test selector".into());
    }
    if let (Some(path), Some(hash)) = (&case.path, &case.hash) {
        let current = confined(root, path)?;
        let bytes =
            read_bounded_file(&root.join(current), 2 * 1024 * 1024).map_err(|e| e.to_string())?;
        let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
        if crate::git::diff_fingerprint(text) != *hash {
            return Err("Test source changed; collect the suite again".into());
        }
    }
    if suite.framework == TestFramework::Cargo {
        if !case
            .filter
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == ':')
        {
            return Err("Invalid Cargo test name".into());
        }
        return Ok(vec!["--".into(), case.filter.clone(), "--exact".into()]);
    }
    let (path, name) = case
        .filter
        .split_once("::")
        .ok_or("Test selector lacks a source path")?;
    let confined_path = confined(root, path)?;
    if confined_path != path || name.is_empty() {
        return Err("Collected source path changed".into());
    }
    if suite.framework == TestFramework::Pytest {
        return Ok(vec!["--".into(), format!("./{}", case.filter)]);
    }
    // Node filters are supplied by the collector as anchored regular expressions.
    selection::arguments(root, suite, &case.filter).map_err(|e| e.to_string())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collected_parameter_ids_are_arguments_and_changed_source_is_rejected() {
        let root = std::env::temp_dir().join(crate::thread_store::random_id("test-cases").unwrap());
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("test_a.py"), "def test_a(): pass\n").unwrap();
        let suite = TestSuite {
            id: "pytest".into(),
            name: "Python".into(),
            framework: TestFramework::Pytest,
            program: "python3".into(),
            arguments: vec!["-m".into(), "pytest".into()],
            source: root.join("pyproject.toml"),
        };
        let case = Case {
            label: "test_a[--flag]".into(),
            filter: "test_a.py::test_a[--flag]".into(),
            path: Some("test_a.py".into()),
            hash: Some(crate::git::diff_fingerprint("def test_a(): pass\n")),
            line: 1,
        };
        assert_eq!(
            run_arguments(&root, &suite, &case).unwrap(),
            vec!["--", "./test_a.py::test_a[--flag]"]
        );
        fs::write(root.join("test_a.py"), "changed").unwrap();
        assert!(run_arguments(&root, &suite, &case).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
