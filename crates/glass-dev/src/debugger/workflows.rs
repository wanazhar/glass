//! Native attach/restart and temporary run-to-cursor breakpoints.
use super::*;
pub(crate) struct Temporary {
    path: PathBuf,
    original: Vec<SourceBreakpoint>,
}
impl DebuggerSession {
    pub(crate) fn attach_profile(
        &mut self,
        args: Value,
        breakpoints: BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
        follow: bool,
    ) -> DebugResult<Value> {
        self.start_profile("attach", args, breakpoints, follow)
    }
    pub(crate) fn restart_profile(&mut self) -> DebugResult<Value> {
        if self.capabilities["supportsRestartRequest"] != true {
            return Err(DebugError::InvalidInput(
                "Adapter does not advertise session restart".into(),
            ));
        }
        self.restore_temporary()?;
        let result = self.restart(json!({}))?;
        if let Some(profile) = &mut self.profile {
            profile.sequence = profile.sequence.saturating_add(1);
            profile.stop = None;
            profile.frame = None;
        }
        Ok(result)
    }
    pub(crate) fn run_to_cursor(
        &mut self,
        stop: ProfileStop,
        path: &Path,
        line: u32,
    ) -> DebugResult<Value> {
        self.profile_frame()?;
        if self.profile_stop() != Some(stop) {
            return Err(DebugError::InvalidInput(
                "Stopped frame changed before run to cursor".into(),
            ));
        }
        if self.temporary.is_some() {
            return Err(DebugError::InvalidInput(
                "A run-to-cursor request is already active".into(),
            ));
        }
        let source = path.canonicalize()?;
        if !source.starts_with(&self.client.root) || line == 0 {
            return Err(DebugError::InvalidInput(
                "Run-to-cursor source must be a project file".into(),
            ));
        }
        let original = self.breakpoints.get(&source).cloned().unwrap_or_default();
        let mut points = original.clone();
        if let Some(point) = points.iter_mut().find(|b| b.line == u64::from(line)) {
            *point = SourceBreakpoint::line(u64::from(line));
        } else {
            points.push(SourceBreakpoint::line(u64::from(line)));
        }
        self.temporary = Some(Temporary {
            path: source.clone(),
            original,
        });
        let result = (|| {
            let response = self.set_source_breakpoints(&source, &points)?;
            let index = points
                .iter()
                .position(|p| p.line == u64::from(line))
                .unwrap();
            if !response["breakpoints"]
                .as_array()
                .and_then(|rows| rows.get(index))
                .is_some_and(|b| {
                    b["verified"] == true && b["line"].as_u64().is_none_or(|n| n == u64::from(line))
                })
            {
                return Err(DebugError::Adapter(
                    "Adapter did not verify the cursor breakpoint".into(),
                ));
            }
            self.profile_frame()?;
            if self.profile_stop() != Some(stop) {
                return Err(DebugError::InvalidInput(
                    "Stopped frame changed before continuing".into(),
                ));
            }
            self.continue_thread(stop.thread_id)
        })();
        if result.is_err() {
            self.restore_temporary()?;
        }
        result
    }
    pub(super) fn restore_temporary(&mut self) -> DebugResult<()> {
        if let Some(temp) = self.temporary.take()
            && let Err(e) = self.set_source_breakpoints(&temp.path, &temp.original)
        {
            self.temporary = Some(temp);
            return Err(DebugError::Adapter(format!(
                "Could not restore run-to-cursor breakpoints: {e}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attach_and_run_to_cursor_restore_original_breakpoints_and_restart_invalidates_stop() {
        if Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("debug-workflows").unwrap());
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("00-main.rs"), "fn one() {}\nfn two() {}\n").unwrap();
        let config = DebugAdapterConfig::new(
            "python3",
            vec![format!(
                "{}/tests/fixtures/fake_dap_workflows.py",
                env!("CARGO_MANIFEST_DIR")
            )],
        );
        let mut d =
            DebuggerSession::start(&root, &config, "fixture", Duration::from_secs(3)).unwrap();
        d.attach_profile(
            json!({"processId":std::process::id()}),
            BTreeMap::new(),
            true,
        )
        .unwrap();
        let source = root.join("00-main.rs");
        let mut original = SourceBreakpoint::line(2);
        original.condition = Some("false".into());
        d.set_source_breakpoints(&source, std::slice::from_ref(&original))
            .unwrap();
        for _ in 0..50 {
            d.profile_frame().unwrap();
            if d.profile_stop().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let stop = d.profile_stop().unwrap();
        d.run_to_cursor(stop, &root.join("00-main.rs"), 2).unwrap();
        for _ in 0..50 {
            d.profile_frame().unwrap();
            if d.profile_stop().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(d.temporary.is_none());
        assert_eq!(d.breakpoints.get(&source), Some(&vec![original]));
        assert_ne!(d.profile_stop(), Some(stop));
        d.restart_profile().unwrap();
        assert_ne!(d.profile_stop(), Some(stop));
        let log = std::fs::read_to_string(root.join("workflow-dap.jsonl")).unwrap();
        assert!(log.contains("\"command\": \"attach\""));
        assert!(log.contains("\"command\": \"restart\""));
        let breakpoints: Vec<_> = log
            .lines()
            .filter_map(|line| {
                let request = serde_json::from_str::<Value>(line).ok()?;
                (request["command"] == "setBreakpoints")
                    .then(|| request["arguments"]["breakpoints"].clone())
            })
            .collect();
        assert!(breakpoints.windows(3).any(|points| {
            points[0][0]["condition"] == "false"
                && points[1][0]["line"] == 2
                && points[1][0].get("condition").is_none()
                && points[2][0]["condition"] == "false"
        }));
        drop(d);
        std::fs::remove_dir_all(root).unwrap();
    }
}
