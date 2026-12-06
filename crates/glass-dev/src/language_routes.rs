//! One language route for editor requests, document synchronization and startup.
use crate::{DevelopmentWorkspace, lsp::LanguageServerConfig};
fn language(path: &str) -> &str {
    match path.rsplit('.').next().unwrap_or("") {
        "rs" => "rust",
        "py" | "pyw" => "python",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "go" => "go",
        "rb" => "ruby",
        "c" | "h" | "cc" | "cpp" | "hpp" => "cpp",
        "java" => "java",
        "json" | "jsonc" => "json",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "sh" | "bash" => "shell",
        other => other,
    }
}
fn matches(name: &str, lang: &str) -> bool {
    name == lang
        || match lang {
            "rust" => name == "rust-analyzer",
            "python" => matches!(name, "pyright" | "basedpyright" | "pylsp"),
            "javascript" | "typescript" => {
                matches!(name, "typescript-language-server" | "vtsls" | "tsserver")
            }
            "go" => name == "gopls",
            "cpp" => name == "clangd",
            "ruby" => name == "ruby-lsp",
            _ => false,
        }
}
fn known(name: &str) -> bool {
    [
        "rust",
        "python",
        "javascript",
        "typescript",
        "go",
        "cpp",
        "ruby",
        "java",
        "json",
        "html",
        "css",
        "shell",
    ]
    .iter()
    .any(|lang| matches(name, lang))
}
pub(crate) fn select(ws: &mut DevelopmentWorkspace, path: &str) -> Result<String, String> {
    if let Some(name) = crate::editor_save::settings(&ws.project().config().editor, path).server {
        return Ok(name);
    }
    let lang = language(path);
    let running: Vec<_> = ws.language().names().map(str::to_owned).collect();
    let mut candidates = running.clone();
    candidates.extend(ws.customization().config().lsp.keys().cloned());
    candidates.sort();
    candidates.dedup();
    let matching: Vec<_> = candidates
        .iter()
        .filter(|name| matches(name, lang))
        .collect();
    if matching.len() == 1 {
        return Ok(matching[0].to_string());
    }
    if matching.is_empty() && running.len() == 1 && !known(&running[0]) {
        return Ok(running[0].clone());
    }
    Err(format!(
        "Configure [editor.languages.{lang}].server for {path}; no unambiguous language server route"
    ))
}
pub(crate) fn resolve(ws: &mut DevelopmentWorkspace, path: &str) -> Result<String, String> {
    let name = select(ws, path)?;
    if !ws.language().names().any(|s| s == name) {
        let config = ws
            .customization()
            .config()
            .lsp
            .get(&name)
            .cloned()
            .ok_or_else(|| {
                format!("Language server {name} is stopped and has no [lsp.{name}] command")
            })?;
        ws.language()
            .start(
                &name,
                &LanguageServerConfig {
                    command: config.command,
                    arguments: config.args,
                },
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(name)
}
pub(crate) fn documents(ws: &mut DevelopmentWorkspace, name: &str) -> Vec<(String, String)> {
    let buffers: Vec<_> = ws
        .project()
        .buffers()
        .map(|b| (b.path.clone(), b.content.clone()))
        .collect();
    buffers
        .into_iter()
        .filter(|(path, _)| select(ws, path).is_ok_and(|s| s == name))
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routes_languages_starts_once_and_synchronizes_only_matching_documents() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("language-routes").unwrap());
        std::fs::create_dir(&root).unwrap();
        let fixture = format!(
            "{}/tests/fixtures/fake_lsp_hierarchy.py",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::write(root.join("glass.toml"),format!("[lsp.rust]\ncommand='python3'\nargs=['{fixture}']\n[lsp.python]\ncommand='python3'\nargs=['{fixture}']\n")).unwrap();
        std::fs::write(root.join("a.rs"), "fn a() {}").unwrap();
        std::fs::write(root.join("b.py"), "def b(): pass").unwrap();
        let mut ws = DevelopmentWorkspace::open(&root).unwrap();
        ws.project_mut()
            .open_buffer("a.rs", crate::development::Actor::local())
            .unwrap();
        ws.project_mut()
            .open_buffer("b.py", crate::development::Actor::local())
            .unwrap();
        assert_eq!(resolve(&mut ws, "b.py").unwrap(), "python");
        assert_eq!(resolve(&mut ws, "a.rs").unwrap(), "rust");
        assert_eq!(resolve(&mut ws, "b.py").unwrap(), "python");
        assert_eq!(ws.language().names().count(), 2);
        assert_eq!(
            documents(&mut ws, "rust")
                .iter()
                .map(|r| r.0.as_str())
                .collect::<Vec<_>>(),
            ["a.rs"]
        );
        assert!(select(&mut ws, "a.go").is_err());
        drop(ws);
        std::fs::remove_dir_all(root).unwrap();
    }
}
