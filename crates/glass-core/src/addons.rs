//! Embedded, inspectable extension catalogue and explicit persistent choices.
use crate::{auth, config, ext, input::KeyReader, modal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub struct Bundle {
    pub name: &'static str,
    pub description: &'static str,
    pub interpreter: &'static str,
    pub file: &'static str,
    pub source: &'static str,
    pub access: &'static str,
}
pub const BUNDLES: &[Bundle] = &[
    Bundle {
        name: "adapters",
        description: "Lazy external ACP agents and DAP debuggers",
        interpreter: "python3",
        file: "adapters.py",
        source: include_str!("../../../products/glass-core/extensions/adapters/adapters.py"),
        access: "Starts only explicitly configured argv in adapters.json, at tool invocation. External agents and debugger execution require separate opt-in flags. Reverse execution requests are refused; processes are stopped when disabled.",
    },
    Bundle {
        name: "browser",
        description: "Browser screenshots and console verification",
        interpreter: "python3",
        file: "browser.py",
        source: include_str!("../../../products/glass-core/extensions/browser/browser.py"),
        access: "Requires optional Python playwright and an explicitly exposed local CDP browser. Creates an isolated browser context and writes screenshots/reports to workspace .gc-artifacts. Does not launch or close your browser.",
    },
    Bundle {
        name: "todo",
        description: "Legacy todo compatibility adapter",
        interpreter: "python3",
        file: "todo.py",
        source: include_str!("../../../products/glass-core/extensions/todo/todo.py"),
        access: "Forwards legacy todo actions to the durable native state.todo checklist. No separate list is maintained; native checklists need no extension.",
    },
    Bundle {
        name: "hashline",
        description: "Read and edit files with line hashes",
        interpreter: "python3",
        file: "hashline.py",
        source: include_str!("../../../products/glass-core/extensions/hashline/hashline.py"),
        access: "Reads and writes workspace files.",
    },
    Bundle {
        name: "codemode",
        description: "Run scripts over host tools",
        interpreter: "node",
        file: "codemode.js",
        source: include_str!("../../../products/glass-core/extensions/codemode/codemode.js"),
        access: "Executes JavaScript and calls host tools. Can change files and run commands.",
    },
    Bundle {
        name: "subagent",
        description: "Delegate a task to a fresh agent",
        interpreter: "python3",
        file: "subagent.py",
        source: include_str!("../../../products/glass-core/extensions/subagent/subagent.py"),
        access: "Starts account-backed delegated agents with shell access. Uses model quota.",
    },
    Bundle {
        name: "cache-warmer",
        description: "Refresh prompt cache while idle",
        interpreter: "python3",
        file: "cache-warmer.py",
        source: include_str!(
            "../../../products/glass-core/extensions/cache-warmer/cache-warmer.py"
        ),
        access: "Requests background provider cache refreshes. Uses model quota even while idle.",
    },
    Bundle {
        name: "mcp-bridge",
        description: "Call MCP servers' tools",
        interpreter: "python3",
        file: "mcp_bridge.py",
        source: include_str!("../../../products/glass-core/extensions/mcp-bridge/mcp_bridge.py"),
        access: "Spawns configured MCP servers and calls their tools; reads ~/.config/glass-core/mcp.json.",
    },
    Bundle {
        name: "verify",
        description: "Run the project verifier after writes",
        interpreter: "python3",
        file: "verify.py",
        source: include_str!("../../../products/glass-core/extensions/verify/verify.py"),
        access: "Runs the configured or detected verify command through the host's bash tool after file writes.",
    },
    Bundle {
        name: "memory",
        description: "Durable project memory across sessions",
        interpreter: "python3",
        file: "memory.py",
        source: include_str!("../../../products/glass-core/extensions/memory/memory.py"),
        access: "Reads and writes ~/.config/glass-core/memory/<project>/; injects the index into the system prompt.",
    },
    Bundle {
        name: "oracle",
        description: "Second opinion from an alternate model",
        interpreter: "python3",
        file: "oracle.py",
        source: include_str!("../../../products/glass-core/extensions/oracle/oracle.py"),
        access: "Sends the current diff to a configured alternate model on your account, read-only; uses model quota.",
    },
    Bundle {
        name: "index",
        description: "Outline source files before reading them",
        interpreter: "python3",
        file: "index.py",
        source: include_str!("../../../products/glass-core/extensions/index/index.py"),
        access: "Reads files in the workspace to report symbol outlines; runs ripgrep when available.",
    },
    Bundle {
        name: "lsp",
        description: "Language-server diagnostics after edits",
        interpreter: "python3",
        file: "lsp.py",
        source: include_str!("../../../products/glass-core/extensions/lsp/lsp.py"),
        access: "Spawns configured language servers in the workspace and reads their diagnostics; reads ~/.config/glass-core/lsp.json.",
    },
];
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    enabled: BTreeSet<String>,
    disabled: BTreeSet<String>,
    custom_enabled: BTreeSet<String>,
}
const MAX_ADDON_PREFERENCES_BYTES: usize = 64 * 1024;

fn load_preferences(path: &std::path::Path) -> Result<Preferences, String> {
    match crate::requests::bounded_optional(path, MAX_ADDON_PREFERENCES_BYTES)? {
        Some(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| "Add-on preferences are invalid; not overwritten".into()),
        None => Ok(Preferences::default()),
    }
}

fn load() -> Result<Preferences, String> {
    load_preferences(&config::config_dir().join("addons.json"))
}
fn save_preferences(path: &std::path::Path, p: &Preferences) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_ADDON_PREFERENCES_BYTES {
        return Err("Add-on preferences exceed the 65536 byte limit".into());
    }
    auth::secure_write(path, &bytes)
}

fn save(p: &Preferences) -> Result<(), String> {
    save_preferences(&config::config_dir().join("addons.json"), p)
}
/// The launch command for one bundled extension, writing its source first.
pub fn bundled_command(name: &str) -> Result<String, String> {
    let bundle = BUNDLES
        .iter()
        .find(|bundle| bundle.name == name)
        .ok_or("unknown bundled extension")?;
    command(bundle)
}
fn command(bundle: &Bundle) -> Result<String, String> {
    let path = config::config_dir()
        .join("extensions/bundled")
        .join(bundle.file);
    auth::secure_write(&path, bundle.source.as_bytes())?;
    // JSON strings are parsed as argument vectors by the host; spaces in HOME are safe.
    serde_json::to_string(&vec![
        bundle.interpreter.to_string(),
        path.to_string_lossy().into_owned(),
    ])
    .map_err(|e| e.to_string())
}
pub fn apply(cfg: &mut config::Config) -> Result<(), String> {
    let preferences = load()?;
    cfg.extensions.retain(|s| !preferences.disabled.contains(s));
    for bundle in BUNDLES
        .iter()
        .filter(|b| preferences.enabled.contains(b.name))
    {
        let cmd = command(bundle)?;
        if !cfg.extensions.contains(&cmd) {
            cfg.extensions.push(cmd);
        }
    }
    for command in preferences.custom_enabled {
        if !preferences.disabled.contains(&command) && !cfg.extensions.contains(&command) {
            cfg.extensions.push(command);
        }
    }
    Ok(())
}
fn enable(
    keys: &KeyReader,
    cfg: &config::Config,
    registry: &mut ext::Registry,
    command: &str,
) -> Result<bool, String> {
    if !crate::permissions::confirm_extension_enable(keys, command, &cfg.workspace) {
        return Ok(false);
    }
    let command_for_worker = command.to_string();
    let workspace = cfg.workspace.clone();
    let model = cfg.model.clone();
    match modal::task(keys, "Starting extension", move |cancel, _| {
        ext::host::Extension::spawn_cancellable(
            &command_for_worker,
            &workspace.to_string_lossy(),
            &model,
            ext::Cancel::from_shared(cancel),
        )
    }) {
        Some(Ok(mut extension)) => {
            // The startup modal's flag is set when the modal closes, on
            // success as well as on cancel. `finish_startup` clears it and
            // hands back the extension's live token, so cancelling a
            // `/extensions` start still works while an extension enabled
            // through it does not stay permanently cancelled.
            let live = extension.finish_startup();
            let names = extension
                .manifest
                .tools
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>();
            let mods = crate::mods::load(&cfg.mods)?;
            if crate::provider::collect_tools(&mods)
                .iter()
                .any(|(name, _, _)| names.contains(&name.as_str()))
            {
                return Err("Extension tool conflicts with an enabled mod or core tool".into());
            }
            registry.register(extension, command)?;
            debug_assert!(
                !live.is_cancelled(),
                "a freshly enabled extension must not start cancelled"
            );
            Ok(true)
        }
        Some(Err(error)) => Err(error),
        None => Ok(false),
    }
}
pub fn manage(
    keys: &KeyReader,
    cfg: &mut config::Config,
    registry: &mut ext::Registry,
) -> Result<(), String> {
    loop {
        let loaded = registry
            .names()
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let mut rows = BUNDLES
            .iter()
            .map(|b| {
                format!(
                    "{} · {} · {}",
                    b.name,
                    if loaded.iter().any(|n| n == b.name) {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    b.description
                )
            })
            .collect::<Vec<_>>();
        let custom = loaded
            .iter()
            .filter(|n| !BUNDLES.iter().any(|b| b.name == n.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        rows.extend(custom.iter().map(|n| format!("{n} · custom · enabled")));
        let prefs = load()?;
        let disabled = prefs
            .disabled
            .iter()
            .filter(|spec| {
                let Ok(args) = ext::host::arguments(spec) else {
                    return true;
                };
                !BUNDLES.iter().any(|b| {
                    args.last().is_some_and(|path| {
                        path == &config::config_dir()
                            .join("extensions/bundled")
                            .join(b.file)
                            .to_string_lossy()
                    })
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        rows.extend(
            disabled
                .iter()
                .map(|spec| format!("Disabled custom · {spec}")),
        );
        let add_index = rows.len();
        rows.push("Add a custom extension…".into());
        let warning_index = rows.len();
        if !registry.failures().is_empty() {
            rows.push("Startup warnings".into());
        }
        let Some(i) = modal::choose(
            keys,
            "Extension manager",
            "Explicit local programs only. Enablement persists globally and updates the active workspace profile.",
            &rows,
        ) else {
            return Ok(());
        };
        if i == warning_index {
            modal::info(
                keys,
                "Extension startup warnings",
                &registry.failures().join("\n\n"),
            );
            continue;
        }
        if i == add_index || i >= BUNDLES.len() + custom.len() {
            let command = if i == add_index {
                let Some(command) = modal::validated_field(
                    keys,
                    "Enable custom extension",
                    "Trusted command or JSON argument vector",
                    "",
                    false,
                    |s| ext::host::arguments(s).map(|_| ()),
                ) else {
                    continue;
                };
                command
            } else {
                let command = disabled[i - BUNDLES.len() - custom.len()].clone();
                match modal::choose(
                    keys,
                    "Disabled extension",
                    &command,
                    &["Inspect command and trust".into(), "Enable and save".into()],
                ) {
                    Some(0) => {
                        modal::info(
                            keys,
                            "Custom extension",
                            &format!(
                                "{command}\n\nLocal executable. Unrestricted mode trusts it with filesystem, network and host-tool access. Opt-in permission profiles apply declared confinement."
                            ),
                        );
                        continue;
                    }
                    Some(1) => command,
                    _ => continue,
                }
            };
            let mut prefs = load()?;
            if enable(keys, cfg, registry, &command)? {
                prefs.disabled.remove(&command);
                prefs.custom_enabled.insert(command.clone());
                if let Err(error) = save(&prefs) {
                    let name = registry
                        .names()
                        .iter()
                        .find(|name| registry.source(name) == Some(command.as_str()))
                        .map(|name| name.to_string());
                    if let Some(name) = name {
                        registry.disable(&name);
                    }
                    return Err(error);
                }
                if !cfg.extensions.contains(&command) {
                    cfg.extensions.push(command);
                }
                crate::profiles::update_active(cfg)?;
            }
            continue;
        }
        let (name, source, access, spec) = if i < BUNDLES.len() {
            let b = &BUNDLES[i];
            (
                b.name.to_string(),
                Some(b.source),
                b.access.to_string(),
                None,
            )
        } else {
            let name = custom[i - BUNDLES.len()].clone();
            let spec = registry.source(&name).map(str::to_string);
            (name, None, "Custom executable: trusted filesystem, network, and host-tool access. Inspect its source before use.".into(), spec)
        };
        let enabled = loaded.contains(&name);
        let actions = vec![
            "Inspect access and details".into(),
            "View bundled source".into(),
            if enabled {
                "Disable and save".into()
            } else {
                "Enable and save".into()
            },
        ];
        match modal::choose(keys, &name, &access, &actions) {
            Some(0) => {
                let details = registry
                    .describe()
                    .into_iter()
                    .find(|s| s.starts_with(&format!("{name} v")))
                    .unwrap_or_else(|| "Not running".into());
                modal::info(
                    keys,
                    "Extension access",
                    &format!(
                        "{details}\n\n{access}\n\nUnrestricted mode trusts extensions as local programs. Opt-in permission profiles enforce declared confinement; inspect capabilities before enabling. Provider-secret environment variables are filtered. Source is copied from this GC binary; no download or package install occurs.\n\n{}",
                        spec.as_deref().unwrap_or("Bundled extension")
                    ),
                );
            }
            Some(1) => modal::info(
                keys,
                "Extension source",
                source.unwrap_or(
                    "Custom source is not embedded. Inspect the configured executable on disk.",
                ),
            ),
            Some(2) => {
                let mut prefs = load()?;
                if enabled {
                    let spec = registry
                        .source(&name)
                        .map(str::to_string)
                        .ok_or("Extension source is unavailable")?;
                    prefs.enabled.remove(&name);
                    prefs.custom_enabled.remove(&spec);
                    prefs.disabled.insert(spec.clone());
                    save(&prefs)?;
                    registry.disable(&name);
                    cfg.extensions.retain(|s| s != &spec);
                } else {
                    let bundle = &BUNDLES[i];
                    let spec = command(bundle)?;
                    if !enable(keys, cfg, registry, &spec)? {
                        continue;
                    }
                    prefs.enabled.insert(name);
                    prefs.disabled.remove(&spec);
                    if let Err(e) = save(&prefs) {
                        registry.disable(bundle.name);
                        return Err(e);
                    }
                    if !cfg.extensions.contains(&spec) {
                        cfg.extensions.push(spec);
                    }
                }
                crate::profiles::update_active(cfg)?;
            }
            _ => {}
        }
    }
}

/// Human-only add-on management. Starting executable code requires confirmation.
pub fn request(
    cfg: &mut config::Config,
    registry: &mut ext::Registry,
    action: &str,
    spec: &str,
    confirmed: bool,
) -> Result<serde_json::Value, String> {
    if !action.is_empty() && action != "list" {
        if !confirmed {
            return Err("Confirm enabling or disabling executable extension code".into());
        }
        let mut prefs = load()?;
        let bundle = BUNDLES.iter().find(|b| b.name == spec);
        let resolved = if let Some(b) = bundle {
            command(b)?
        } else {
            spec.into()
        };
        if action != "reload" && (resolved.is_empty() || resolved.len() > 4096) {
            return Err("Choose a bundle or extension command".into());
        }
        match action {
            "enable" => {
                let mods = crate::mods::load(&cfg.mods)?;
                let reserved = crate::provider::collect_tools(&mods)
                    .into_iter()
                    .map(|(name, _, _)| name)
                    .collect::<Vec<_>>();
                registry.enable_with_reserved(&resolved, &cfg.workspace, &cfg.model, &reserved)?;
                prefs.disabled.remove(&resolved);
                if let Some(b) = bundle {
                    prefs.enabled.insert(b.name.into());
                } else {
                    prefs.custom_enabled.insert(resolved.clone());
                }
                if !cfg.extensions.contains(&resolved) {
                    cfg.extensions.push(resolved);
                }
            }
            "disable" => {
                if let Some(b) = bundle {
                    prefs.enabled.remove(b.name);
                }
                prefs.custom_enabled.remove(&resolved);
                prefs.disabled.insert(resolved.clone());
                cfg.extensions.retain(|s| s != &resolved);
                registry.reload(&cfg.extensions, &cfg.workspace, &cfg.model);
            }
            "reload" => registry.reload(&cfg.extensions, &cfg.workspace, &cfg.model),
            _ => return Err("Choose list, enable, disable or reload".into()),
        }
        save(&prefs)?;
    }
    Ok(snapshot(cfg, registry))
}

pub fn snapshot(cfg: &config::Config, registry: &ext::Registry) -> serde_json::Value {
    serde_json::json!({"configured":cfg.extensions,"loaded":registry.names(),"failures":registry.failures(),"bundles":BUNDLES.iter().map(|b|serde_json::json!({"name":b.name,"description":b.description,"access":b.access})).collect::<Vec<_>>()} )
}

/// Global preferences only: inspecting them never starts an extension or opens a session.
fn global_bundle_spec(bundle: &Bundle) -> String {
    serde_json::to_string(&vec![
        bundle.interpreter.to_string(),
        config::config_dir()
            .join("extensions/bundled")
            .join(bundle.file)
            .to_string_lossy()
            .into_owned(),
    ])
    .unwrap()
}
pub(crate) fn global_settings(cfg: &config::Config) -> Result<serde_json::Value, String> {
    let prefs = load()?;
    let known: BTreeSet<String> = BUNDLES.iter().map(global_bundle_spec).collect();
    let mut rows:Vec<serde_json::Value>=BUNDLES.iter().map(|bundle|{
        let spec=global_bundle_spec(bundle);
        serde_json::json!({"id":bundle.name,"name":bundle.name,"description":bundle.description,"enabled":!prefs.disabled.contains(&spec) && (prefs.enabled.contains(bundle.name)||prefs.custom_enabled.contains(&spec)||cfg.extensions.contains(&spec))})
    }).collect();
    let custom: BTreeSet<String> = cfg
        .extensions
        .iter()
        .chain(prefs.custom_enabled.iter())
        .chain(prefs.disabled.iter())
        .filter(|spec| !known.contains(*spec))
        .cloned()
        .collect();
    rows.extend(custom.into_iter().map(|spec|serde_json::json!({"id":spec,"name":"Custom extension","description":spec,"enabled":!prefs.disabled.contains(&spec)&&(prefs.custom_enabled.contains(&spec)||cfg.extensions.contains(&spec))})));
    Ok(serde_json::json!(rows))
}
pub(crate) fn global_toggle(name: &str, enabled: bool) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 4096 || name.chars().any(char::is_control) {
        return Err("Enter an extension bundle name or command up to 4096 characters".into());
    }
    let bundle = BUNDLES.iter().find(|b| b.name == name);
    let spec = match bundle {
        Some(bundle) if enabled => command(bundle)?,
        Some(bundle) => global_bundle_spec(bundle),
        None => name.to_string(),
    };
    let mut prefs = load()?;
    if enabled {
        prefs.disabled.remove(&spec);
        if let Some(bundle) = bundle {
            prefs.enabled.insert(bundle.name.into());
        } else {
            prefs.custom_enabled.insert(spec);
        }
    } else {
        if let Some(bundle) = bundle {
            prefs.enabled.remove(bundle.name);
        }
        prefs.custom_enabled.remove(&spec);
        prefs.disabled.insert(spec);
    }
    save(&prefs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addon_preferences_refuse_oversized_reads_and_writes() {
        let path = std::env::temp_dir().join(format!(
            "gc-addon-prefs-{}-{}.json",
            std::process::id(),
            crate::auth::random(8).unwrap()
        ));
        std::fs::write(&path, vec![b' '; MAX_ADDON_PREFERENCES_BYTES + 1]).unwrap();
        let error = load_preferences(&path).unwrap_err();
        assert!(error.contains("65536 byte limit"), "{error}");
        std::fs::remove_file(&path).unwrap();

        let mut preferences = Preferences::default();
        preferences
            .custom_enabled
            .insert("x".repeat(MAX_ADDON_PREFERENCES_BYTES));
        let error = save_preferences(&path, &preferences).unwrap_err();
        assert!(error.contains("65536 byte limit"), "{error}");
        assert!(!path.exists(), "oversized preferences are never written");
    }
}
