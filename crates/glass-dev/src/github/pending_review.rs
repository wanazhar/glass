//! Submit one reviewed, head/base-pinned batch with no application-level retry.
use super::pr_workbench::{self as service, Detail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Comment {
    pub path: String,
    pub line: u64,
    pub side: String,
    pub body: String,
}
fn payload(
    detail: &Detail,
    event: &str,
    body: &str,
    comments: &[Comment],
) -> Result<Value, String> {
    if !matches!(event, "COMMENT" | "APPROVE" | "REQUEST_CHANGES")
        || body.len() > 16384
        || event != "APPROVE" && body.trim().is_empty()
    {
        return Err(
            "Enter a review summary (up to 16384 bytes); approval may have an empty summary".into(),
        );
    }
    if comments.len() > 100
        || comments.iter().any(|c| {
            c.path.is_empty()
                || c.path.len() > 4096
                || c.path.chars().any(char::is_control)
                || c.line == 0
                || c.line > u64::from(u32::MAX)
                || !matches!(c.side.as_str(), "LEFT" | "RIGHT")
                || c.body.trim().is_empty()
                || c.body.len() > 16384
        })
    {
        return Err("A draft review comment has an invalid location, body, or exceeds the 100 comment limit".into());
    }
    Ok(json!({"commit_id":detail.pull.head_ref_oid,"event":event,"body":body,"comments":comments}))
}
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
pub(crate) fn submit(
    root: &Path,
    detail: &Detail,
    event: &str,
    body: &str,
    comments: &[Comment],
) -> Result<(), String> {
    let before = |e| format!("Review was not sent: {e}");
    service::check_head(root, detail).map_err(|e| before(e.to_string()))?;
    let data = payload(detail, event, body, comments).map_err(before)?;
    let bytes = serde_json::to_vec(&data).map_err(|e| before(e.to_string()))?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err(before("Review exceeds 2 MiB".into()));
    }
    let path = std::env::temp_dir().join(
        crate::thread_store::random_id("glass-review-body").map_err(|e| before(e.to_string()))?,
    );
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|e| before(e.to_string()))?;
    let temporary = Temporary(path);
    file.write_all(&bytes).map_err(|e| before(e.to_string()))?;
    drop(file);
    service::request(root,vec!["api".into(),"--method".into(),"POST".into(),format!("repos/{}/pulls/{}/reviews",detail.repository,detail.pull.number),"--input".into(),temporary.0.to_string_lossy().into_owned()]).map_err(|e|format!("Review submission outcome uncertain: {e}. Check the PR before confirming another attempt."))?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batch_payload_pins_commit_and_preserves_comment_sides() {
        let d=Detail{repository:"owner/repo".into(),pull:serde_json::from_value(json!({"number":1,"title":"title","headRefOid":"a".repeat(40),"headRefName":"topic","baseRefName":"main","baseRefOid":"b".repeat(40),"url":"https://github.com/owner/repo/pull/1"})).unwrap(),body:String::new(),files:Vec::new(),file_page:1,threads:Vec::new(),next_threads:None,checks:Vec::new()};
        let comments = vec![
            Comment {
                path: "a.rs".into(),
                line: 3,
                side: "LEFT".into(),
                body: "deleted line".into(),
            },
            Comment {
                path: "a.rs".into(),
                line: 4,
                side: "RIGHT".into(),
                body: "added line".into(),
            },
        ];
        let p = payload(&d, "COMMENT", "review", &comments).unwrap();
        assert_eq!(p["comments"][0]["side"], "LEFT");
        assert_eq!(p["comments"][1]["line"], 4);
        assert_eq!(p["commit_id"], "a".repeat(40));
        assert!(payload(&d, "COMMENT", "", &comments).is_err());
        assert!(payload(&d, "APPROVE", "", &comments).is_ok());
    }
}
