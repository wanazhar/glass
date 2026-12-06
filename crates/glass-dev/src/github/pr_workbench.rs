//! Native PR review transport. Reads and writes use bounded, explicit gh calls.
use super::*;
const LIMIT: usize = 2 * 1024 * 1024;
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Pull {
    pub number: u64,
    pub title: String,
    pub head_ref_oid: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    #[serde(default)]
    pub base_ref_oid: String,
    pub url: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub status_check_rollup: Vec<Value>,
}
impl Pull {
    pub(crate) fn readiness(&self) -> &'static str {
        if self.is_draft {
            return "DRAFT";
        }
        let mut pending = false;
        for check in &self.status_check_rollup {
            let conclusion = check["conclusion"].as_str().unwrap_or_default();
            let state = check["state"].as_str().unwrap_or_default();
            let status = check["status"].as_str().unwrap_or_default();
            if matches!(
                conclusion,
                "FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
            ) || matches!(state, "ERROR" | "FAILURE")
            {
                return "FAIL";
            }
            if conclusion.is_empty()
                || matches!(
                    state,
                    "EXPECTED" | "PENDING" | "QUEUED" | "IN_PROGRESS" | "WAITING"
                )
                || (!status.is_empty() && status != "COMPLETED")
            {
                pending = true;
            }
        }
        if pending { "RUNNING" } else { "READY" }
    }
}
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub path: String,
    pub status: String,
    pub patch: Option<String>,
}
#[derive(Clone, Debug)]
pub(crate) struct Thread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub side: String,
    pub resolved: bool,
    pub outdated: bool,
    pub comments: Vec<Comment>,
    pub more_comments: Option<String>,
}
#[derive(Clone, Debug)]
pub(crate) struct Comment {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub hunk: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub name: String,
    pub status: String,
    pub conclusion: String,
}
impl Check {
    pub(crate) fn outcome(&self) -> &'static str {
        let conclusion = self.conclusion.as_str();
        let state = self.status.as_str();
        if matches!(
            conclusion,
            "FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
        ) || matches!(state, "ERROR" | "FAILURE")
        {
            "FAILED"
        } else if conclusion == "SKIPPED" || state == "SKIPPED" {
            "SKIPPED"
        } else if conclusion.is_empty()
            || matches!(
                state,
                "EXPECTED" | "PENDING" | "QUEUED" | "IN_PROGRESS" | "WAITING"
            )
        {
            "PENDING"
        } else {
            "PASSED"
        }
    }
}
#[derive(Clone, Debug)]
pub(crate) struct Detail {
    pub repository: String,
    pub pull: Pull,
    pub body: String,
    pub files: Vec<File>,
    pub file_page: u32,
    pub threads: Vec<Thread>,
    pub next_threads: Option<String>,
    pub checks: Vec<Check>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct Anchor {
    pub path: String,
    pub line: u64,
    pub side: String,
}
#[derive(Clone, Debug)]
pub(crate) enum Write {
    Comment {
        anchor: Anchor,
        body: String,
    },
    Reply {
        comment: u64,
        body: String,
    },
    Resolve {
        thread: String,
        resolved: bool,
    },
    BatchReview {
        event: String,
        body: String,
        comments: Vec<super::pending_review::Comment>,
    },
}
pub(crate) fn repository(root: &Path) -> DevelopmentResult<String> {
    match read_origin(root) {
        RemoteProbe::Value(value) => parse_github_remote(&value)
            .map(|r| r.name_with_owner)
            .ok_or_else(|| {
                DevelopmentError::Config(
                    "Configure a GitHub origin before opening PR review".into(),
                )
            }),
        _ => Err(DevelopmentError::Config("GitHub origin unavailable".into())),
    }
}
pub(super) fn request(root: &Path, mut args: Vec<String>) -> DevelopmentResult<Value> {
    if args.first().is_some_and(|arg| arg == "api") {
        args.extend(["--hostname".into(), "github.com".into()]);
    }
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let (status, out, err) = run_gh_capture(root, &refs, Duration::from_secs(20), LIMIT)?;
    if !status.success() {
        return Err(DevelopmentError::Process(format!(
            "GitHub request failed: {}",
            String::from_utf8_lossy(&err)
                .chars()
                .take(2048)
                .collect::<String>()
        )));
    }
    let value: Value = serde_json::from_slice(&out)?;
    if value.get("errors").is_some() {
        return Err(DevelopmentError::Process(format!(
            "GitHub GraphQL request failed: {}",
            value["errors"]
        )));
    }
    Ok(value)
}
fn api(root: &Path, endpoint: String) -> DevelopmentResult<Value> {
    request(root, vec!["api".into(), endpoint])
}
fn graphql(root: &Path, query: &str, fields: Vec<(&str, String)>) -> DevelopmentResult<Value> {
    let mut args = vec![
        "api".into(),
        "graphql".into(),
        "-f".into(),
        format!("query={query}"),
    ];
    for (name, value) in fields {
        args.push(if name == "number" {
            "-F".into()
        } else {
            "-f".into()
        });
        args.push(format!("{name}={value}"));
    }
    request(root, args)
}
pub(crate) fn list(root: &Path) -> DevelopmentResult<(String, Vec<Pull>)> {
    let repo = repository(root)?;
    let value = request(
        root,
        vec![
            "pr".into(),
            "list".into(),
            "--repo".into(),
            format!("github.com/{repo}"),
            "--state".into(),
            "open".into(),
            "--limit".into(),
            "50".into(),
            "--json".into(),
            "number,title,headRefOid,headRefName,baseRefName,baseRefOid,url,isDraft,statusCheckRollup"
                .into(),
        ],
    )?;
    Ok((repo, serde_json::from_value(value)?))
}
fn pull(root: &Path, repo: &str, number: u64) -> DevelopmentResult<Value> {
    request(
        root,
        vec![
            "pr".into(),
            "view".into(),
            number.to_string(),
            "--repo".into(),
            format!("github.com/{repo}"),
            "--json".into(),
            "number,title,headRefOid,headRefName,baseRefName,baseRefOid,url,body,statusCheckRollup,state"
                .into(),
        ],
    )
}
const THREADS: &str = r#"query($owner:String!,$name:String!,$number:Int!,$after:String){repository(owner:$owner,name:$name){pullRequest(number:$number){headRefOid reviewThreads(first:50,after:$after){pageInfo{hasNextPage endCursor}nodes{id path line diffSide isResolved isOutdated comments(first:20){pageInfo{hasNextPage endCursor}nodes{databaseId body diffHunk author{login}}}}}}}}"#;
fn parse_thread(node: &Value) -> Thread {
    let comments = node["comments"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|comment| {
            Some(Comment {
                id: comment["databaseId"].as_u64()?,
                author: comment
                    .pointer("/author/login")
                    .and_then(Value::as_str)
                    .unwrap_or("deleted user")
                    .into(),
                body: comment["body"].as_str().unwrap_or_default().into(),
                hunk: comment["diffHunk"].as_str().unwrap_or_default().into(),
            })
        })
        .collect();
    Thread {
        id: node["id"].as_str().unwrap_or_default().into(),
        path: node["path"].as_str().unwrap_or_default().into(),
        line: node["line"].as_u64(),
        side: node["diffSide"].as_str().unwrap_or("RIGHT").into(),
        resolved: node["isResolved"].as_bool() == Some(true),
        outdated: node["isOutdated"].as_bool() == Some(true),
        comments,
        more_comments: next(&node["comments"]),
    }
}
fn next(connection: &Value) -> Option<String> {
    (connection
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        == Some(true))
    .then(|| {
        connection
            .pointer("/pageInfo/endCursor")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
    .flatten()
}
pub(crate) fn detail(
    root: &Path,
    repo: &str,
    number: u64,
    file_page: u32,
    after: Option<&str>,
) -> DevelopmentResult<Detail> {
    if repository(root)? != repo {
        return Err(DevelopmentError::Conflict(
            "GitHub origin changed. Reopen PR review.".into(),
        ));
    }
    if number == 0 || file_page == 0 || file_page > 100 {
        return Err(DevelopmentError::InvalidInput(
            "Invalid PR number or file page".into(),
        ));
    }
    let value = pull(root, repo, number)?;
    let pull: Pull = serde_json::from_value(value.clone())?;
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| DevelopmentError::Config("Invalid GitHub repository".into()))?;
    let mut fields = vec![
        ("owner", owner.into()),
        ("name", name.into()),
        ("number", number.to_string()),
    ];
    if let Some(after) = after {
        fields.push(("after", after.into()));
    }
    let threads = graphql(root, THREADS, fields)?;
    let pr = &threads["data"]["repository"]["pullRequest"];
    if pr["headRefOid"].as_str() != Some(&pull.head_ref_oid) {
        return Err(DevelopmentError::Conflict(
            "PR changed while loading. Refresh the review.".into(),
        ));
    }
    let files = api(
        root,
        format!("repos/{repo}/pulls/{number}/files?per_page=100&page={file_page}"),
    )?;
    let files = files
        .as_array()
        .ok_or_else(|| DevelopmentError::Process("GitHub returned invalid file data".into()))?
        .iter()
        .filter_map(|file| {
            Some(File {
                path: file["filename"].as_str()?.into(),
                status: file["status"].as_str().unwrap_or("changed").into(),
                patch: file["patch"].as_str().map(str::to_owned),
            })
        })
        .collect();
    let checks = value["statusCheckRollup"]
        .as_array()
        .into_iter()
        .flatten()
        .take(200)
        .map(|check| Check {
            name: check["name"]
                .as_str()
                .or_else(|| check["context"].as_str())
                .unwrap_or("check")
                .into(),
            status: check["status"]
                .as_str()
                .or_else(|| check["state"].as_str())
                .unwrap_or_default()
                .into(),
            conclusion: check["conclusion"].as_str().unwrap_or_default().into(),
        })
        .collect();
    let latest = self_head(root, repo, number)?;
    if latest.0 != pull.head_ref_oid || latest.1 != pull.base_ref_oid {
        return Err(DevelopmentError::Conflict(
            "PR changed while loading file patches. Refresh.".into(),
        ));
    }
    Ok(Detail {
        repository: repo.into(),
        pull,
        body: value["body"].as_str().unwrap_or_default().into(),
        files,
        file_page,
        threads: pr["reviewThreads"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(parse_thread)
            .collect(),
        next_threads: next(&pr["reviewThreads"]),
        checks,
    })
}
pub(crate) fn more_comments(
    root: &Path,
    detail: &Detail,
    thread: &Thread,
) -> DevelopmentResult<Thread> {
    check_head(root, detail)?;
    let query = r#"query($id:ID!,$after:String){node(id:$id){... on PullRequestReviewThread{id path line diffSide isResolved isOutdated pullRequest{number repository{nameWithOwner}} comments(first:20,after:$after){pageInfo{hasNextPage endCursor}nodes{databaseId body diffHunk author{login}}}}}}"#;
    let mut fields = vec![("id", thread.id.clone())];
    if let Some(cursor) = &thread.more_comments {
        fields.push(("after", cursor.clone()));
    }
    let value = graphql(root, query, fields)?;
    let node = &value["data"]["node"];
    if node.pointer("/pullRequest/number").and_then(Value::as_u64) != Some(detail.pull.number)
        || !node
            .pointer("/pullRequest/repository/nameWithOwner")
            .and_then(Value::as_str)
            .is_some_and(|repo| repo.eq_ignore_ascii_case(&detail.repository))
    {
        return Err(DevelopmentError::Conflict(
            "Review thread no longer belongs to this PR".into(),
        ));
    }
    Ok(parse_thread(node))
}
fn self_head(root: &Path, repo: &str, number: u64) -> DevelopmentResult<(String, String)> {
    let value = pull(root, repo, number)?;
    Ok((
        value["headRefOid"].as_str().unwrap_or_default().into(),
        value["baseRefOid"].as_str().unwrap_or_default().into(),
    ))
}
pub(super) fn check_head(root: &Path, detail: &Detail) -> DevelopmentResult<()> {
    if repository(root)? != detail.repository {
        return Err(DevelopmentError::Conflict(
            "Repository changed. Reload PR review.".into(),
        ));
    }
    let current = pull(root, &detail.repository, detail.pull.number)?;
    if current["headRefOid"].as_str() != Some(&detail.pull.head_ref_oid)
        || current["baseRefOid"].as_str() != Some(&detail.pull.base_ref_oid)
        || detail.pull.base_ref_oid.is_empty()
        || current["state"].as_str() != Some("OPEN")
    {
        return Err(DevelopmentError::Conflict(
            "PR head or state changed. Refresh before publishing review feedback.".into(),
        ));
    }
    Ok(())
}
pub(crate) fn write(root: &Path, detail: &Detail, action: &Write) -> DevelopmentResult<()> {
    if let Write::BatchReview {
        event,
        body,
        comments,
    } = action
    {
        return super::pending_review::submit(root, detail, event, body, comments)
            .map_err(DevelopmentError::Process);
    }
    check_head(root, detail)?;
    let repo = &detail.repository;
    let number = detail.pull.number;
    let body = match action {
        Write::Comment { body, .. } | Write::Reply { body, .. } => Some(body),
        _ => None,
    };
    if body.is_some_and(|body| body.trim().is_empty() || body.len() > 16 * 1024) {
        return Err(DevelopmentError::InvalidInput(
            "Review feedback requires 1–16384 bytes".into(),
        ));
    }
    let mut fields = Vec::new();
    let endpoint = match action {
        Write::Comment { anchor, body } => {
            if anchor.line == 0
                || !matches!(anchor.side.as_str(), "LEFT" | "RIGHT")
                || !detail
                    .files
                    .iter()
                    .filter(|file| file.path == anchor.path)
                    .any(|file| {
                        file.patch.as_ref().is_some_and(|patch| {
                            anchors(&file.path, patch).iter().any(|(_, a)| {
                                a.as_ref()
                                    .is_some_and(|a| a.line == anchor.line && a.side == anchor.side)
                            })
                        })
                    })
            {
                return Err(DevelopmentError::InvalidInput(
                    "Choose a line in a loaded PR file".into(),
                ));
            }
            fields.extend([
                ("body", body.clone()),
                ("commit_id", detail.pull.head_ref_oid.clone()),
                ("path", anchor.path.clone()),
                ("line", anchor.line.to_string()),
                ("side", anchor.side.clone()),
            ]);
            format!("repos/{repo}/pulls/{number}/comments")
        }
        Write::Reply { comment, body } => {
            if !detail
                .threads
                .iter()
                .flat_map(|t| &t.comments)
                .any(|c| c.id == *comment)
            {
                return Err(DevelopmentError::Conflict(
                    "Reply target is no longer in this review".into(),
                ));
            }
            fields.push(("body", body.clone()));
            format!("repos/{repo}/pulls/{number}/comments/{comment}/replies")
        }
        Write::BatchReview {
            event,
            body,
            comments,
        } => {
            return super::pending_review::submit(root, detail, event, body, comments)
                .map_err(DevelopmentError::Process);
        }
        Write::Resolve { thread, resolved } => {
            if !detail.threads.iter().any(|t| t.id == *thread) {
                return Err(DevelopmentError::Conflict(
                    "Thread is no longer loaded".into(),
                ));
            }
            let mutation = if *resolved {
                "resolveReviewThread"
            } else {
                "unresolveReviewThread"
            };
            let query = format!(
                "mutation($id:ID!){{{mutation}(input:{{threadId:$id}}){{thread{{id isResolved}}}}}}"
            );
            graphql(root, &query, vec![("id", thread.clone())])?;
            return Ok(());
        }
    };
    let mut args = vec!["api".into(), "--method".into(), "POST".into(), endpoint];
    for (name, value) in fields {
        args.push(if name == "line" {
            "-F".into()
        } else {
            "-f".into()
        });
        args.push(format!("{name}={value}"));
    }
    request(root, args)?;
    Ok(())
}
/// Map a selected patch row to GitHub's current line/side coordinates.
pub(crate) fn anchors(path: &str, patch: &str) -> Vec<(String, Option<Anchor>)> {
    let (mut old, mut new) = (0u64, 0u64);
    let mut active = false;
    patch
        .lines()
        .take(50_000)
        .map(|text| {
            if text.starts_with("@@ ") {
                let fields: Vec<_> = text.split_whitespace().collect();
                old = fields
                    .get(1)
                    .and_then(|s| s.strip_prefix('-'))
                    .and_then(|s| s.split(',').next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                new = fields
                    .get(2)
                    .and_then(|s| s.strip_prefix('+'))
                    .and_then(|s| s.split(',').next())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                active = true;
                return (text.into(), None);
            }
            let anchor = if active {
                match text.as_bytes().first() {
                    Some(b'+') => {
                        let line = new;
                        new = new.saturating_add(1);
                        Some((line, "RIGHT"))
                    }
                    Some(b'-') => {
                        let line = old;
                        old = old.saturating_add(1);
                        Some((line, "LEFT"))
                    }
                    Some(b' ') => {
                        let line = new;
                        old = old.saturating_add(1);
                        new = new.saturating_add(1);
                        Some((line, "RIGHT"))
                    }
                    _ => None,
                }
            } else {
                None
            };
            (
                text.into(),
                anchor
                    .filter(|(line, _)| *line > 0)
                    .map(|(line, side)| Anchor {
                        path: path.into(),
                        line,
                        side: side.into(),
                    }),
            )
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patch_anchors_distinguish_deleted_added_and_context_lines() {
        let rows = anchors(
            "a",
            "@@ -3,2 +3,2 @@\n-old\n+new\n context\n\\ No newline at end of file",
        );
        assert!(rows[0].1.is_none());
        assert_eq!(rows[1].1.as_ref().unwrap().side, "LEFT");
        assert_eq!(rows[2].1.as_ref().unwrap().line, 3);
        assert_eq!(rows[3].1.as_ref().unwrap().line, 4);
        assert!(rows[4].1.is_none());
    }
}
