//! Stop-pinned interactive evaluations and variable assignments.
use super::*;
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Context {
    pub pid: u32,
    pub stop: ProfileStop,
    pub frame: i64,
}
#[derive(Clone, Debug)]
pub(crate) struct Local {
    pub name: String,
    pub value: String,
    pub kind: String,
    pub reference: Option<i64>,
    pub parent: i64,
    pub expression: Option<String>,
    pub read_only: bool,
}
#[derive(Clone)]
pub(crate) struct Frame {
    pub id: i64,
    pub name: String,
}
pub(crate) struct Snapshot {
    pub context: Context,
    pub frames: Vec<Frame>,
    pub locals: Vec<Local>,
    pub can_set: bool,
}
fn invalid(message: &str) -> DebugError {
    DebugError::InvalidInput(message.into())
}
fn text(value: &str) -> DebugResult<()> {
    if value.trim().is_empty()
        || value.len() > 4096
        || value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        Err(invalid(
            "Enter 1–4096 bytes without terminal control characters",
        ))
    } else {
        Ok(())
    }
}
fn locals(value: &Value, parent: i64) -> Vec<Local> {
    value["variables"]
        .as_array()
        .into_iter()
        .flatten()
        .take(64)
        .filter_map(|row| {
            let name = row["name"].as_str()?;
            let value = row["value"].as_str()?;
            if name.len() > 4096 || value.len() > 65536 {
                return None;
            }
            Some(Local {
                name: name.into(),
                value: value.into(),
                kind: row["type"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(128)
                    .collect(),
                parent,
                reference: row["variablesReference"].as_i64().filter(|r| *r > 0),
                expression: row["evaluateName"]
                    .as_str()
                    .filter(|s| s.len() <= 4096)
                    .map(str::to_owned),
                read_only: row["presentationHint"]["attributes"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|a| a == "readOnly")),
            })
        })
        .collect()
}
impl DebuggerSession {
    fn console_epoch(&mut self, context: &Context) -> DebugResult<()> {
        self.profile_frame()?;
        if self.adapter_pid() != context.pid || self.profile_stop() != Some(context.stop) {
            return Err(invalid(
                "Stopped debugger context changed; reload the console",
            ));
        }
        Ok(())
    }
    fn console_validate(&mut self, context: &Context) -> DebugResult<()> {
        self.console_epoch(context)?;
        let stack = self.editor_stack(context.stop.thread_id)?;
        if !stack["stackFrames"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|f| f["id"].as_i64() == Some(context.frame)))
        {
            return Err(invalid("Selected frame is no longer in the stopped thread"));
        }
        self.console_epoch(context)
    }
    pub(crate) fn console_snapshot(
        &mut self,
        stop: ProfileStop,
        frame: Option<i64>,
    ) -> DebugResult<Snapshot> {
        self.profile_frame()?;
        if self.profile_stop() != Some(stop) {
            return Err(invalid(
                "Stopped debugger context changed; reload the console",
            ));
        }
        let value = self.editor_stack(stop.thread_id)?;
        let frames: Vec<_> = value["stackFrames"]
            .as_array()
            .into_iter()
            .flatten()
            .take(32)
            .filter_map(|f| {
                Some(Frame {
                    id: f["id"].as_i64().filter(|id| *id > 0)?,
                    name: f["name"]
                        .as_str()
                        .unwrap_or("frame")
                        .chars()
                        .take(128)
                        .collect(),
                })
            })
            .collect();
        let frame = frame
            .or_else(|| frames.first().map(|f| f.id))
            .ok_or_else(|| invalid("Stopped thread has no stack frame"))?;
        if !frames.iter().any(|f| f.id == frame) {
            return Err(invalid("Selected frame is no longer in the stopped thread"));
        }
        let context = Context {
            pid: self.adapter_pid(),
            stop,
            frame,
        };
        let scopes = self.client.request(
            "scopes",
            json!({"frameId":frame}),
            self.timeout.min(Duration::from_secs(2)),
        )?;
        let mut rows = Vec::new();
        for scope in scopes["scopes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| {
                s["presentationHint"] == "locals"
                    || s["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case("locals"))
            })
            .take(8)
        {
            if let Some(reference) = scope["variablesReference"].as_i64().filter(|r| *r > 0) {
                rows.extend(locals(&self.editor_variables(reference)?, reference));
                if rows.len() >= 64 {
                    break;
                }
            }
        }
        rows.truncate(64);
        self.console_epoch(&context)?;
        Ok(Snapshot {
            context,
            frames,
            locals: rows,
            can_set: self.capabilities["supportsSetVariable"] == true
                || self.capabilities["supportsSetExpression"] == true,
        })
    }
    pub(crate) fn console_children(
        &mut self,
        context: &Context,
        reference: i64,
    ) -> DebugResult<Vec<Local>> {
        positive_id(reference, "variables reference")?;
        self.console_validate(context)?;
        let rows = locals(&self.editor_variables(reference)?, reference);
        self.console_epoch(context)?;
        Ok(rows)
    }
    pub(crate) fn console_evaluate(
        &mut self,
        context: &Context,
        expression: &str,
    ) -> DebugResult<Value> {
        text(expression)?;
        self.console_validate(context)?;
        let result=self.evaluate(expression,Some(context.frame),"repl").map_err(|e|DebugError::Adapter(format!("Evaluation failed or its outcome is uncertain: {e}. Inspect program state before retrying.")))?;
        self.console_epoch(context).map_err(|e| {
            DebugError::Adapter(format!(
                "Evaluation was sent; stopped context then changed: {e}. Inspect program state."
            ))
        })?;
        Ok(result)
    }
    pub(crate) fn console_assign(
        &mut self,
        context: &Context,
        local: &Local,
        value: &str,
    ) -> DebugResult<Value> {
        text(value)?;
        self.console_validate(context)?;
        let current = locals(&self.editor_variables(local.parent)?, local.parent);
        let row = current
            .iter()
            .find(|row| row.name == local.name)
            .ok_or_else(|| invalid("Selected variable is no longer present"))?;
        if row.value != local.value || row.expression != local.expression || row.read_only {
            return Err(invalid(
                "Variable changed or is read-only; reload locals before editing",
            ));
        }
        let (method, args) = if self.capabilities["supportsSetVariable"] == true {
            (
                "setVariable",
                json!({"variablesReference":positive_id(local.parent,"variables reference")?,"name":local.name,"value":value}),
            )
        } else if self.capabilities["supportsSetExpression"] == true {
            let expression = local
                .expression
                .as_deref()
                .ok_or_else(|| invalid("This variable has no evaluable name for setExpression"))?;
            (
                "setExpression",
                json!({"expression":expression,"value":value,"frameId":context.frame}),
            )
        } else {
            return Err(invalid("This adapter does not support editing variables"));
        };
        self.console_epoch(context)?;
        let result=self.client.request(method,args,self.timeout.min(Duration::from_secs(5))).map_err(|e|DebugError::Adapter(format!("Assignment failed or its outcome is uncertain: {e}. Reload locals before retrying.")))?;
        self.console_epoch(context).map_err(|e| {
            DebugError::Adapter(format!(
                "Assignment was sent; stopped context then changed: {e}. Reload locals."
            ))
        })?;
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn console_pins_frames_rechecks_values_and_supports_both_assignment_protocols() {
        if Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        for expression_only in [false, true] {
            let root =
                std::env::temp_dir().join(crate::thread_store::random_id("console-dap").unwrap());
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("00-main.rs"), "fn main() {}").unwrap();
            if expression_only {
                std::fs::write(root.join(".fake-expression-only"), "").unwrap();
            }
            let config = DebugAdapterConfig::new(
                "python3",
                vec![format!(
                    "{}/tests/fixtures/fake_dap_console.py",
                    env!("CARGO_MANIFEST_DIR")
                )],
            );
            let mut d =
                DebuggerSession::start(&root, &config, "fixture", Duration::from_secs(3)).unwrap();
            d.launch_profile(json!({}), BTreeMap::new(), true).unwrap();
            for _ in 0..50 {
                d.profile_frame().unwrap();
                if d.profile_stop().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let stop = d.profile_stop().unwrap();
            let snap = d.console_snapshot(stop, None).unwrap();
            assert_eq!(snap.context.frame, 10);
            let ctx = snap.context;
            let local = snap.locals[0].clone();
            assert_eq!(
                d.console_evaluate(&ctx, "count + 1").unwrap()["result"],
                "42"
            );
            let mut wrong = ctx.clone();
            wrong.frame = 999;
            assert!(d.console_evaluate(&wrong, "count + 1").is_err());
            assert_eq!(d.console_assign(&ctx, &local, "55").unwrap()["value"], "55");
            assert!(
                d.console_assign(&ctx, &local, "55")
                    .unwrap_err()
                    .to_string()
                    .contains("Variable changed")
            );
            let receipts = std::fs::read_to_string(root.join("console-dap.jsonl")).unwrap();
            let commands: Vec<Value> = receipts
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(
                commands
                    .iter()
                    .filter(|r| r["command"] == "setVariable" || r["command"] == "setExpression")
                    .count(),
                1
            );
            assert!(commands.iter().any(|r| r["command"]
                == if expression_only {
                    "setExpression"
                } else {
                    "setVariable"
                }));
            let mut stale = ctx;
            stale.stop.sequence += 1;
            assert!(d.console_assign(&stale, &local, "55").is_err());
            drop(d);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn debugger_values_preserve_parent_references_and_read_only_attributes() {
        let rows = locals(
            &json!({"variables":[{"name":"count","value":"42","type":"int","variablesReference":8,"evaluateName":"obj.count","presentationHint":{"attributes":["readOnly"]}}]}),
            7,
        );
        assert_eq!(rows[0].parent, 7);
        assert_eq!(rows[0].reference, Some(8));
        assert!(rows[0].read_only);
        assert_eq!(rows[0].expression.as_deref(), Some("obj.count"));
        assert!(text("x + 1").is_ok());
        assert!(text("x\u{1b}[2J").is_err());
        assert!(text(&"x".repeat(4097)).is_err());
    }
}
