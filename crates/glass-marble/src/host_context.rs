//! Live self-model and host facts injected into a Marble's turn instructions.

use crate::toolbook::ToolInfo;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct HostFacts {
    pub os: String,
    pub hostname: String,
    pub arch: &'static str,
    pub workspace: PathBuf,
    pub browser_available: bool,
    pub desktop: Value,
    pub apps: Vec<String>,
}

pub fn gather(workspace: &Path, desktop: Value, browser_available: bool) -> HostFacts {
    HostFacts {
        os: os_name(),
        hostname: hostname(),
        arch: std::env::consts::ARCH,
        workspace: workspace.to_path_buf(),
        browser_available,
        desktop,
        apps: installed_app_names(12),
    }
}

pub fn block(marble: &str, tools: &[ToolInfo], facts: &HostFacts) -> String {
    let mut out = format!(
        "[You and this host — generated live]\nYou are {marble}, a persona inside Marble, the owner's always-on personal assistant server (glass-marble) on this Linux host; the owner talks to it from the Marble iOS app.\nHost: {}, {}, {}; workspace {}; browser {}.\nDesktop: {}.\n",
        facts.os,
        facts.hostname,
        facts.arch,
        facts.workspace.display(),
        if facts.browser_available {
            "available"
        } else {
            "unavailable"
        },
        desktop_summary(&facts.desktop),
    );
    if !facts.apps.is_empty() {
        out.push_str(&format!(
            "Launchable apps include: {}.\n",
            facts.apps.join(", ")
        ));
    }
    out.push_str("Your exact tools:\n");
    for tool in tools {
        out.push_str(&format!("- {} — {}\n", tool.name, concise_use(tool)));
    }
    let desktop = tools
        .iter()
        .any(|tool| crate::desktop::DESKTOP_TOOLS.contains(&tool.name.as_str()));
    if desktop {
        out.push_str("You have glass.desktop.*, so you own the managed desktop; never hand desktop work to another Marble.\n");
    }
    out.push_str("Pick the fastest tool that gets the task done: shell/CLI or workspace tools for local work, browser tools for web pages, and desktop tools for GUI work. Trust tool results: launch focused:true means type now; do not re-observe or screenshot just to confirm. Batch independent tool calls in one response. Do the task without narrating plans, and do not end with offers or questions unless something is actually blocked.\n");
    out
}

fn concise_use(tool: &ToolInfo) -> String {
    match tool.name.as_str() {
        "bash" => "shell/CLI work that does not need a GUI".into(),
        "web_search" => "current facts and source discovery".into(),
        "web_fetch" => "read one static web page".into(),
        "state" => "track multi-step work and durable notes".into(),
        "subagent" => "parallel independent lookups".into(),
        "ask_user_question" => "only when a person-only decision blocks progress".into(),
        crate::tools::WORKSPACE_LIST => "list workspace files".into(),
        crate::tools::WORKSPACE_READ => "read workspace files".into(),
        crate::tools::WORKSPACE_SEARCH => "search workspace text".into(),
        crate::tools::WORKSPACE_WRITE => "write workspace files".into(),
        crate::tools::MARBLE_LIST => "see other Marbles and routed results".into(),
        crate::tools::MARBLE_ASK => "ask a specialist when you lack needed tools".into(),
        crate::tools::MARBLE_HANDOFF => "give ownership of a request to another Marble".into(),
        crate::tools::MARBLE_DELEGATE => "split independent specialist work".into(),
        crate::tools::TOOLS_LIST => "inspect your current tools before refusing".into(),
        crate::tools::TOOLS_DESCRIBE => "read one tool's exact manual".into(),
        crate::tools::TOOLS_TIP => "save a lesson about a tool".into(),
        crate::tools::REPLY_ATTACH => "show a file when it was not auto-attached".into(),
        crate::tools::CHART_CREATE => "render numeric comparisons as a chart".into(),
        crate::tools::SCREEN_CAPTURE => "capture and attach the host screen".into(),
        crate::desktop::DESKTOP_STATUS => {
            "desktop health only; never required before acting".into()
        }
        crate::desktop::DESKTOP_SCREENSHOT => "capture the managed desktop image".into(),
        crate::desktop::DESKTOP_OBSERVE => {
            "read accessibility controls when a result is insufficient".into()
        }
        crate::desktop::DESKTOP_ACT => "activate an observed accessible control".into(),
        crate::desktop::DESKTOP_INPUT => "click, type and press keys; use steps for batches".into(),
        crate::desktop::DESKTOP_LAUNCH_APP => "open GUI apps by plain name/id or list apps".into(),
        crate::desktop::DESKTOP_WINDOWS => "list open desktop windows".into(),
        crate::desktop::DESKTOP_WAIT => "wait only for a change already in progress".into(),
        name if name.starts_with("glass.browser.") => "interactive web page work".into(),
        _ => tool
            .when
            .split('.')
            .next()
            .unwrap_or(tool.when.as_str())
            .chars()
            .take(90)
            .collect(),
    }
}

fn desktop_summary(status: &Value) -> String {
    let session = status["sessionId"].as_str().unwrap_or_default();
    if session.is_empty() {
        return "managed virtual X11 desktop is not started yet; desktop tools start it automatically".into();
    }
    let environment = status["environment"].as_str().unwrap_or("unknown");
    let server = status["displayServer"].as_str().unwrap_or("x11");
    let display = status["displayId"].as_str().unwrap_or("unknown display");
    let width = status["width"].as_u64().unwrap_or_default();
    let height = status["height"].as_u64().unwrap_or_default();
    let lease = status["lease"].as_str().unwrap_or("unknown");
    format!(
        "managed virtual {environment} desktop on {server} {display}, {width}x{height}, lease {lease}"
    )
}

fn os_name() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                line.strip_prefix("PRETTY_NAME=")
                    .map(|value| value.trim_matches('"').to_owned())
            })
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Linux".into())
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown-host".into())
}

fn installed_app_names(limit: usize) -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        roots.push(PathBuf::from(data).join("applications"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for root in data_dirs.split(':').filter(|root| !root.is_empty()) {
        roots.push(PathBuf::from(root).join("applications"));
    }
    roots.push(PathBuf::from("/var/lib/snapd/desktop/applications"));
    installed_app_names_from_roots(&roots, limit)
}

fn installed_app_names_from_roots(roots: &[PathBuf], limit: usize) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten().take(512) {
            let path = entry.path();
            if path
                .extension()
                .is_none_or(|extension| extension != "desktop")
            {
                continue;
            }
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            if desktop_entry_hidden(&contents) {
                continue;
            }
            if let Some(name) = desktop_entry_name(&contents) {
                names.insert(name);
            }
            if names.len() >= limit {
                return names.into_iter().collect();
            }
        }
    }
    names.into_iter().take(limit).collect()
}

fn desktop_entry_name(contents: &str) -> Option<String> {
    let mut in_entry = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if in_entry && let Some(name) = line.strip_prefix("Name=") {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.chars().take(48).collect());
            }
        }
    }
    None
}

fn desktop_entry_hidden(contents: &str) -> bool {
    contents.lines().any(|line| {
        let line = line.trim();
        line == "Hidden=true" || line == "NoDisplay=true"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn host_block_lists_real_tools_and_host_facts() {
        let root =
            std::env::temp_dir().join(format!("marble-host-context-{}", crate::next_request_id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("org.gnome.TextEditor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Text Editor\nExec=gnome-text-editor\n",
        )
        .unwrap();
        std::fs::write(
            root.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nNoDisplay=true\n",
        )
        .unwrap();
        let apps = installed_app_names_from_roots(std::slice::from_ref(&root), 8);
        assert_eq!(apps, vec!["Text Editor"]);
        let facts = HostFacts {
            os: "Ubuntu 24.04 LTS".into(),
            hostname: "marble-host".into(),
            arch: "aarch64",
            workspace: PathBuf::from("/srv/work"),
            browser_available: true,
            desktop: json!({"sessionId":"s","environment":"gnome","displayServer":"x11","displayId":":1024","width":1280,"height":800,"lease":"agent"}),
            apps,
        };
        let tools = vec![
            crate::toolbook::desktop_info(crate::desktop::DESKTOP_LAUNCH_APP),
            crate::toolbook::desktop_info(crate::desktop::DESKTOP_INPUT),
        ];
        let block = block("Lead", &tools, &facts);
        assert!(block.contains("always-on personal assistant server"));
        assert!(block.contains("Ubuntu 24.04 LTS"));
        assert!(block.contains("marble-host"));
        assert!(block.contains("aarch64"));
        assert!(block.contains(":1024"));
        assert!(block.contains("1280x800"));
        assert!(block.contains("Text Editor"));
        assert!(block.contains("glass.desktop.launch_app"));
        assert!(block.contains("glass.desktop.input"));
        assert!(block.contains("never hand desktop work"));
        assert!(block.contains("focused:true means type now"));
        let _ = std::fs::remove_dir_all(root);
    }
}
