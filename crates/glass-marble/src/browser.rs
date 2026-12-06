use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PROBE_LIMIT: u64 = 1024 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq)]
pub struct BrowserTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

pub fn resolve_binary(
    explicit: Option<&Path>,
    core: &Path,
    cwd: &Path,
    path: Option<&OsStr>,
) -> Result<Option<PathBuf>, String> {
    if let Some(explicit) = explicit {
        return resolve_program(explicit, cwd, path)
            .map(Some)
            .ok_or_else(|| format!("browser binary not found: {}", explicit.display()));
    }

    if let Some(core) = resolve_program(core, cwd, path)
        && let Some(parent) = core.parent()
        && let Some(browser) = canonical_file(&parent.join("glass-browser"))
    {
        return Ok(Some(browser));
    }

    Ok(resolve_program(Path::new("glass-browser"), cwd, path))
}

pub fn resolve_program(program: &Path, cwd: &Path, path: Option<&OsStr>) -> Option<PathBuf> {
    if program.is_absolute() || program.components().count() > 1 {
        let candidate = if program.is_absolute() {
            program.to_path_buf()
        } else {
            cwd.join(program)
        };
        return canonical_file(&candidate);
    }

    path.into_iter()
        .flat_map(std::env::split_paths)
        .find_map(|directory| canonical_file(&directory.join(program)))
        .or_else(|| canonical_file(&cwd.join(program)))
}

fn canonical_file(path: &Path) -> Option<PathBuf> {
    path.is_file().then(|| path.canonicalize().ok()).flatten()
}

pub fn discover_tools(binary: &Path) -> Vec<BrowserTool> {
    match request_tools(binary) {
        Ok(tools) => tools,
        Err(error) => {
            tracing::warn!(path = %binary.display(), %error, "could not read browser MCP catalog");
            Vec::new()
        }
    }
}

fn request_tools(binary: &Path) -> Result<Vec<BrowserTool>, String> {
    let mut child = Command::new(binary)
        .args(["--mcp", "--tool-profile", "agent"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start browser MCP: {error}"))?;
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        return Err("browser MCP stdin is unavailable".into());
    };
    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "glass-marble", "version": env!("CARGO_PKG_VERSION")}
            }
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
    ];
    for request in requests {
        if let Err(error) = writeln!(stdin, "{request}") {
            let _ = child.kill();
            return Err(format!("could not request browser MCP catalog: {error}"));
        }
    }
    drop(stdin);

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        return Err("browser MCP stdout is unavailable".into());
    };
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .by_ref()
            .take(PROBE_LIMIT)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("browser MCP catalog request timed out".into());
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait for browser MCP: {error}"));
            }
        }
    };
    if !status.success() {
        return Err(format!("browser MCP exited with {status}"));
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let bytes = receiver
        .recv_timeout(remaining)
        .map_err(|_| "browser MCP catalog response timed out".to_string())?
        .map_err(|error| format!("could not read browser MCP catalog: {error}"))?;
    parse_tools(&bytes)
}

fn parse_tools(bytes: &[u8]) -> Result<Vec<BrowserTool>, String> {
    let mut response = None;
    for line in bytes.split(|byte| *byte == b'\n') {
        if let Ok(value) = serde_json::from_slice::<Value>(line)
            && value["id"] == 2
        {
            response = Some(value);
            break;
        }
    }
    let response = response.ok_or("browser MCP did not return tools/list")?;
    if let Some(error) = response.get("error") {
        return Err(format!("browser MCP tools/list failed: {error}"));
    }
    let tools = response["result"]["tools"]
        .as_array()
        .ok_or("browser MCP tools/list had no tools array")?;
    Ok(tools
        .iter()
        .filter_map(|tool| {
            let name = tool["name"].as_str()?;
            name.starts_with("browser_").then(|| BrowserTool {
                name: name.to_owned(),
                description: tool["description"].as_str().unwrap_or_default().to_owned(),
                input_schema: tool["inputSchema"].clone(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "marble-browser-resolution-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn executable(&self, path: impl AsRef<Path>) -> PathBuf {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "").unwrap();
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn browser_binary_resolution_prefers_explicit_then_core_sibling_then_path() {
        let dir = TestDir::new("order");
        let explicit = dir.executable("explicit/browser");
        let sibling = dir.executable("core/glass-browser");
        let core = dir.executable("core/glass-core");
        let path_browser = dir.executable("path/glass-browser");
        let search_path = std::env::join_paths([path_browser.parent().unwrap()]).unwrap();

        assert_eq!(
            resolve_binary(Some(&explicit), &core, &dir.0, Some(&search_path)).unwrap(),
            Some(explicit.canonicalize().unwrap())
        );
        assert_eq!(
            resolve_binary(None, &core, &dir.0, Some(&search_path)).unwrap(),
            Some(sibling.canonicalize().unwrap())
        );

        let missing_core = dir.0.join("missing-core");
        assert_eq!(
            resolve_binary(None, &missing_core, &dir.0, Some(&search_path)).unwrap(),
            Some(path_browser.canonicalize().unwrap())
        );
    }

    #[test]
    fn browser_binary_resolution_rejects_a_missing_explicit_path() {
        let dir = TestDir::new("missing");
        let error = resolve_binary(
            Some(Path::new("missing-browser")),
            Path::new("glass-core"),
            &dir.0,
            None,
        )
        .unwrap_err();
        assert!(error.contains("browser binary not found"));
    }

    #[test]
    fn browser_mcp_catalog_parser_keeps_browser_tool_schemas() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {
                "tools": [
                    {"name": "browser_navigate", "description": "Example: {\"url\":\"https://example.com\"}", "inputSchema": {"type":"object"}},
                    {"name": "not_browser", "description": "", "inputSchema": {}}
                ]
            }
        });
        let bytes = format!("{}\n", response).into_bytes();
        let tools = parse_tools(&bytes).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "browser_navigate");
        assert_eq!(tools[0].input_schema["type"], "object");
    }
}
