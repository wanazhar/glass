//! Capability-aware advanced breakpoints; data IDs never leave their stop epoch.
use super::*;
#[derive(Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct Settings {
    pub functions: Vec<String>,
    pub exceptions: Option<Vec<String>>,
}
#[derive(Clone, Debug)]
pub(crate) struct DataPoint {
    pub expression: String,
    pub access: String,
}
impl DebuggerSession {
    pub(crate) fn prepare_advanced(&mut self, settings: Settings) -> DebugResult<()> {
        self.validate_advanced(&settings)?;
        self.advanced_settings = settings;
        Ok(())
    }
    pub(crate) fn advanced_capabilities(&self) -> Value {
        self.capabilities.clone()
    }
    pub(crate) fn validate_advanced(&self, settings: &Settings) -> DebugResult<()> {
        if settings.functions.len() > 64
            || settings
                .functions
                .iter()
                .any(|s| s.trim().is_empty() || s.len() > 512 || s.chars().any(char::is_control))
        {
            return Err(DebugError::InvalidInput(
                "Use at most 64 function names of 1–512 bytes".into(),
            ));
        }
        if !settings.functions.is_empty()
            && self.capabilities["supportsFunctionBreakpoints"] != true
        {
            return Err(DebugError::InvalidInput(
                "This adapter does not support function breakpoints".into(),
            ));
        }
        if let Some(filters) = &settings.exceptions
            && (filters.len() > 64
                || filters.iter().any(|f| {
                    !self.capabilities["exceptionBreakpointFilters"]
                        .as_array()
                        .is_some_and(|rows| {
                            rows.iter().any(|row| row["filter"].as_str() == Some(f))
                        })
                }))
        {
            return Err(DebugError::InvalidInput(
                "Choose exception filters advertised by this adapter".into(),
            ));
        }

        Ok(())
    }
    pub(crate) fn apply_advanced(&mut self, settings: &Settings) -> DebugResult<Value> {
        self.validate_advanced(settings)?;
        let mut result = json!({});
        if self.capabilities["supportsFunctionBreakpoints"] == true {
            result["functions"]=self.client.request("setFunctionBreakpoints",json!({"breakpoints":settings.functions.iter().map(|name|json!({"name":name})).collect::<Vec<_>>()}),self.timeout)?;
        }
        if let Some(filters) = &settings.exceptions {
            result["exceptions"] = self.set_exception_breakpoints(filters)?;
        }
        Ok(result)
    }
    pub(crate) fn data_info(
        &mut self,
        expression: &str,
        frame: i64,
        access: &str,
    ) -> DebugResult<Value> {
        if self.capabilities["supportsDataBreakpoints"] != true {
            return Err(DebugError::InvalidInput(
                "This adapter does not support data breakpoints".into(),
            ));
        }
        if expression.trim().is_empty()
            || expression.len() > 512
            || expression.chars().any(char::is_control)
            || !matches!(access, "read" | "write" | "readWrite")
        {
            return Err(DebugError::InvalidInput(
                "Enter an expression and read/write/readWrite access".into(),
            ));
        }
        let value = self.client.request(
            "dataBreakpointInfo",
            json!({"name":expression,"frameId":positive_id(frame,"frame")?}),
            self.timeout,
        )?;
        if value["dataId"]
            .as_str()
            .is_none_or(|s| s.is_empty() || s.len() > 16384)
        {
            return Err(DebugError::InvalidInput(
                value["description"]
                    .as_str()
                    .unwrap_or("No data breakpoint is available here")
                    .into(),
            ));
        }
        if !value["accessTypes"]
            .as_array()
            .map_or(access == "write", |types| types.iter().any(|s| s == access))
        {
            return Err(DebugError::InvalidInput(format!(
                "Adapter does not support {access} access for this expression"
            )));
        }
        Ok(value)
    }
    /// Re-resolve every expression in this stop before replacing the complete set.
    pub(crate) fn apply_data(
        &mut self,
        points: &[DataPoint],
        thread: i64,
        stop: ProfileStop,
    ) -> DebugResult<Value> {
        if points.len() > 16 {
            return Err(DebugError::InvalidInput(
                "Use at most 16 data breakpoints".into(),
            ));
        }
        if self.capabilities["supportsDataBreakpoints"] != true {
            return Err(DebugError::InvalidInput(
                "This adapter does not support data breakpoints".into(),
            ));
        }
        let frame = self.stack_trace(thread)?["stackFrames"]
            .get(0)
            .and_then(|f| f["id"].as_i64())
            .filter(|id| *id > 0)
            .ok_or_else(|| DebugError::InvalidInput("Stopped thread has no frame".into()))?;
        let mut values = Vec::new();
        for point in points {
            let info = self.data_info(&point.expression, frame, &point.access)?;
            values.push(json!({"dataId":info["dataId"],"accessType":point.access}));
        }
        self.profile_frame()?;
        if self.profile_stop() != Some(stop) {
            return Err(DebugError::InvalidInput(
                "Stopped frame changed before applying data breakpoints".into(),
            ));
        }
        let response = self.client.request(
            "setDataBreakpoints",
            json!({"breakpoints":values}),
            self.timeout,
        )?;
        self.data_points = points.to_vec();
        Ok(response)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn advanced_breakpoints_validate_capabilities_and_resolve_data_at_each_stop() {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("advanced-dap").unwrap());
        std::fs::create_dir(&root).unwrap();
        let config = DebugAdapterConfig::new(
            "python3",
            vec![format!(
                "{}/tests/fixtures/fake_dap_advanced.py",
                env!("CARGO_MANIFEST_DIR")
            )],
        );
        let mut d =
            DebuggerSession::start(&root, &config, "fixture", Duration::from_secs(10)).unwrap();
        d.prepare_advanced(Settings {
            functions: vec!["main".into()],
            exceptions: Some(vec!["raised".into()]),
        })
        .unwrap();
        d.launch_profile(json!({}), BTreeMap::new(), true).unwrap();
        for _ in 0..10 {
            d.profile_frame().unwrap();
            if d.profile_stop().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let stop = d.profile_stop().unwrap();
        let points = vec![DataPoint {
            expression: "count".into(),
            access: "write".into(),
        }];
        let response = d.apply_data(&points, 1, stop).unwrap();
        assert_eq!(response["breakpoints"][0]["verified"], true);
        assert_eq!(d.data_points.len(), 1);
        let mut line = SourceBreakpoint::line(1);
        line.log_message = Some("count={count}".into());
        d.set_source_breakpoints(&root.join("00-main.rs"), &[line])
            .unwrap();
        let receipts = std::fs::read_to_string(root.join("advanced-dap.jsonl")).unwrap();
        assert!(receipts.contains("setFunctionBreakpoints"));
        assert!(receipts.contains("setExceptionBreakpoints"));
        assert!(receipts.contains("logMessage"));
        d.capabilities["supportsDataBreakpoints"] = json!(false);
        assert!(d.apply_data(&points, 1, stop).is_err());
        d.capabilities["supportsLogPoints"] = json!(false);
        let mut bp = SourceBreakpoint::line(1);
        bp.log_message = Some("value".into());
        assert!(d.validate_source_breakpoints(&[bp]).is_err());
        drop(d);
        std::fs::remove_dir_all(root).unwrap();
    }
}
