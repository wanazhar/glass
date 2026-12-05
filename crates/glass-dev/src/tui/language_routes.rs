//! Configured editor servers start on the workspace actor when a document opens.
use std::sync::mpsc::{Receiver, TryRecvError};
#[derive(Default)]
pub(super) struct View {
    path: String,
    server: Option<String>,
    error: Option<String>,
    pub(super) diagnostics: Option<String>,
    pending: Option<Receiver<Result<String, String>>>,
    status_at_request: Option<String>,
}
impl View {
    fn finish(&mut self, result: Result<String, String>, focused_path: &str, status: &mut String) {
        self.pending = None;
        self.server = result
            .as_ref()
            .ok()
            .filter(|name| !name.is_empty())
            .cloned();
        self.error = result.as_ref().err().cloned();
        let owns_status = self.status_at_request.take().as_deref() == Some(status.as_str())
            && (status.starts_with("Opened ") || status.starts_with("Language service ·"));
        if self.path == focused_path && self.diagnostics.is_none() && owns_status {
            match result {
                Ok(name) if name.is_empty() => {}
                Ok(name) => *status = format!("Language service · {name}"),
                Err(error) => *status = error,
            }
        }
    }

    pub(super) fn health_label(&self, focused_path: &str) -> Option<String> {
        if focused_path.is_empty() || self.path != focused_path {
            return None;
        }
        if self.pending.is_some() {
            return Some("LSP STARTING".into());
        }
        if let Some(server) = &self.server {
            return Some(format!("LSP READY {server}"));
        }
        let error = self
            .error
            .as_deref()
            .unwrap_or("no server configured")
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect::<String>();
        Some(format!("LSP UNAVAILABLE · {error}"))
    }
}
impl super::state::DevTuiState {
    pub(super) fn poll_language_route(&mut self, worker: &super::snapshot::SnapshotWorker) -> bool {
        if let Some(path) = self.language_route.diagnostics.clone() {
            if path != self.focused_editor_path {
                self.language_route.diagnostics = None;
                self.problems.fix_notice =
                    Some("The active file changed; request diagnostics again".into());
                return true;
            }
            if self.language_route.path == path && self.language_route.pending.is_none() {
                if let Some(server) = self.language_route.server.clone() {
                    match self.tool_request(
                        "glass.lsp.diagnostics",
                        serde_json::json!({"server":server,"path":path}),
                        false,
                    ) {
                        Ok((call, context)) => match self.queue_tool_request(call, context) {
                            Ok(()) => {
                                self.language_route.diagnostics = None;
                                return true;
                            }
                            Err(error) => {
                                self.problems.fix_notice = Some(error);
                                self.language_route.diagnostics = None;
                                return true;
                            }
                        },
                        Err(error) if error.contains("workspace busy") => return false,
                        Err(error) => {
                            self.problems.fix_notice = Some(error);
                            self.language_route.diagnostics = None;
                            return true;
                        }
                    }
                } else {
                    let error = self.language_route.error.clone().unwrap_or_else(|| {
                        "Choose a server name and command for this language".into()
                    });
                    self.language_route.diagnostics = None;
                    self.problems.open = false;
                    self.open_palette_with("lsp start ");
                    self.palette_error = Some(error);
                    return true;
                }
            }
        }
        let view = &mut self.language_route;
        if let Some(rx) = &view.pending {
            match rx.try_recv() {
                Ok(result) => {
                    view.finish(result, &self.focused_editor_path, &mut self.status);
                    return true;
                }
                Err(TryRecvError::Empty) => return false,
                Err(_) => {
                    view.pending = None;
                    return true;
                }
            }
        }
        if !self.focused_editor_path.is_empty() && view.path != self.focused_editor_path {
            view.path = self.focused_editor_path.clone();
            view.server = None;
            view.error = None;
            match worker.language_route(view.path.clone()) {
                Ok(rx) => {
                    view.pending = Some(rx);
                    view.status_at_request = Some(self.status.clone());
                }
                Err(e) => self.status = e,
            }
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_startup_keeps_newer_action_feedback_and_retains_health() {
        for result in [Ok("pyright".into()), Err("server failed to start".into())] {
            let mut view = View {
                path: "src/service.py".into(),
                status_at_request: Some("Opened service.py".into()),
                ..View::default()
            };
            let mut status = "Applied file refactor across 3 paths".to_string();
            let succeeded = result.is_ok();
            view.finish(result, "src/service.py", &mut status);
            assert_eq!(status, "Applied file refactor across 3 paths");
            let health = view.health_label("src/service.py").unwrap();
            assert!(health.contains(if succeeded {
                "READY pyright"
            } else {
                "server failed"
            }));
        }
        let mut view = View {
            path: "src/service.py".into(),
            status_at_request: Some("Opened service.py".into()),
            ..View::default()
        };
        let mut status = "Opened service.py".to_string();
        view.finish(
            Err("server failed to start".into()),
            "src/service.py",
            &mut status,
        );
        assert_eq!(status, "server failed to start");
    }

    #[test]
    fn language_startup_keeps_action_feedback_already_present_when_requested() {
        for message in [
            "Applied file refactor across 3 paths",
            "Source opened · helper.rs:2:4",
            "Saved src/service.py",
        ] {
            let mut view = View {
                path: "src/service.py".into(),
                status_at_request: Some(message.into()),
                ..View::default()
            };
            let mut status = message.to_string();
            view.finish(Ok("pyright".into()), "src/service.py", &mut status);
            assert_eq!(status, message);
            assert_eq!(
                view.health_label("src/service.py").as_deref(),
                Some("LSP READY pyright")
            );
        }
    }

    #[test]
    fn language_health_survives_status_replacement() {
        let mut view = View {
            path: "src/service.py".into(),
            ..View::default()
        };
        assert_eq!(
            view.health_label("src/service.py").as_deref(),
            Some("LSP UNAVAILABLE · no server configured")
        );
        let (_tx, rx) = std::sync::mpsc::channel();
        view.pending = Some(rx);
        assert_eq!(
            view.health_label("src/service.py").as_deref(),
            Some("LSP STARTING")
        );
        view.pending = None;
        view.server = Some("pyright".into());
        assert_eq!(
            view.health_label("src/service.py").as_deref(),
            Some("LSP READY pyright")
        );
        assert_eq!(view.health_label("src/other.py"), None);
    }
}
