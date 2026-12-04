//! Reviewed PR lifecycle operations. Creation/merge never push or bypass repository rules.
use super::pr_workbench as service;
use serde_json::{Value, json};
use std::{fs::OpenOptions, io::Write, path::Path};
#[derive(Clone, Debug)]
pub(crate) enum Action {
    Create {
        title: String,
        body: String,
        head: String,
        base: String,
        draft: bool,
    },
    Edit {
        title: String,
        body: String,
        base: String,
    },
    Draft(bool),
    Reviewers {
        users: Vec<String>,
        teams: Vec<String>,
    },
    State(bool),
    Merge(String),
}
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub repository: String,
    pub number: Option<u64>,
    pub action: Action,
    pub summary: Vec<String>,
    snapshot: Value,
}
fn request(root: &Path, args: Vec<String>) -> Result<Value, String> {
    service::request(root, args).map_err(|e| e.to_string())
}
fn get(root: &Path, path: String) -> Result<Value, String> {
    request(root, vec!["api".into(), path])
}
fn bounded(value: &str, max: usize, empty: bool) -> Result<(), String> {
    if (!empty && value.trim().is_empty())
        || value.len() > max
        || value
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        Err("Enter bounded text without control characters".into())
    } else {
        Ok(())
    }
}
fn branch(value: &str) -> Result<(), String> {
    bounded(value, 256, false)?;
    if value.chars().any(char::is_whitespace)
        || value.starts_with('-')
        || value.contains("..")
        || value.contains(['~', '^', ':', '?', '*', '[', '\\'])
        || value.ends_with('/')
        || value.ends_with(".lock")
    {
        return Err("Enter a Git branch name".into());
    }
    Ok(())
}
fn ref_tip(root: &Path, repo: &str, name: &str) -> Result<String, String> {
    branch(name)?;
    let encoded = url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>();
    let value = get(root, format!("repos/{repo}/git/ref/heads/{encoded}"))?;
    let tip = value["object"]["sha"]
        .as_str()
        .filter(|id| crate::git::is_commit_id(id))
        .ok_or("Published branch tip unavailable; push the branch first")?;
    Ok(tip.into())
}
fn projection(value: &Value) -> Value {
    json!({"head":value["head"]["sha"],"base":value["base"]["sha"],"baseRef":value["base"]["ref"],"state":value["state"],"draft":value["draft"],"title":value["title"],"body":value["body"],"updated":value["updated_at"],"merged":value["merged"],"mergeState":value["mergeable_state"],"node":value["node_id"]})
}
fn merge_allowed(snapshot: &Value, configuration: &Value, method: &str) -> Result<(), String> {
    let flag = match method {
        "merge" => "allow_merge_commit",
        "squash" => "allow_squash_merge",
        "rebase" => "allow_rebase_merge",
        _ => return Err("Unknown merge method".into()),
    };
    if configuration[flag] != true {
        return Err(format!("Repository does not allow {method} merges"));
    }
    if snapshot["state"] != "open"
        || snapshot["draft"] == true
        || snapshot["merged"] == true
        || snapshot["mergeable_state"] != "clean"
    {
        return Err(format!(
            "Merge blocked: state {}, draft {}, merge status {}. Review checks and required approvals, then refresh.",
            snapshot["state"], snapshot["draft"], snapshot["mergeable_state"]
        ));
    }
    Ok(())
}
pub(crate) fn prepare(
    root: &Path,
    repo: &str,
    number: Option<u64>,
    expected: Option<(&str, &str)>,
    mut action: Action,
) -> Result<Plan, String> {
    if service::repository(root).map_err(|e| e.to_string())? != repo {
        return Err("GitHub origin changed; reopen PR workbench".into());
    }
    let mut summary = vec![format!("Repository {repo}")];
    let snapshot = if let Action::Create {
        title,
        body,
        head,
        base,
        draft,
    } = &mut action
    {
        bounded(title, 256, false)?;
        bounded(body, 65536, true)?;
        if base.is_empty() {
            *base = get(root, format!("repos/{repo}"))?["default_branch"]
                .as_str()
                .ok_or("Default branch unavailable")?
                .into();
        }
        let head_id = ref_tip(root, repo, head)?;
        let base_id = ref_tip(root, repo, base)?;
        if head == base {
            return Err("Choose different head and base branches".into());
        }
        summary.push(format!(
            "Create {}PR: {title}\n{head} @ {head_id} → {base} @ {base_id}\n{body}",
            if *draft { "draft " } else { "" }
        ));
        json!({"head":head_id,"base":base_id})
    } else {
        let number = number
            .filter(|n| *n > 0)
            .ok_or("Select a pull request first")?;
        let value = get(root, format!("repos/{repo}/pulls/{number}"))?;
        let snapshot = projection(&value);
        if !snapshot["head"]
            .as_str()
            .is_some_and(crate::git::is_commit_id)
            || !snapshot["base"]
                .as_str()
                .is_some_and(crate::git::is_commit_id)
        {
            return Err("PR revision unavailable".into());
        }
        if expected.is_some_and(|(head, base)| snapshot["head"] != head || snapshot["base"] != base)
        {
            return Err("PR revision changed; refresh before preparing an action".into());
        }
        if snapshot["merged"] == true {
            return Err("This PR has already merged".into());
        }
        summary.push(format!(
            "PR #{number} · head {} · base {}\nCurrent state {} · draft {}\nMerge status {}",
            snapshot["head"],
            snapshot["base"],
            snapshot["state"],
            snapshot["draft"],
            snapshot["mergeState"]
        ));
        match &action {
            Action::Edit { title, body, base } => {
                bounded(title, 256, false)?;
                bounded(body, 65536, true)?;
                branch(base)?;
                summary.push(format!(
                    "Update title: {title}\nBase: {} → {base}\nDescription:\n{body}",
                    snapshot["baseRef"]
                ));
            }
            Action::Draft(draft) => {
                if snapshot["state"] != "open" {
                    return Err("Reopen the PR before changing draft status".into());
                }
                summary.push(
                    if *draft {
                        "Convert this PR to draft"
                    } else {
                        "Mark this PR ready for review"
                    }
                    .into(),
                );
            }
            Action::Reviewers { users, teams } => {
                if users.len() + teams.len() == 0
                    || users.len() + teams.len() > 15
                    || users.iter().chain(teams).any(|name| {
                        name.is_empty()
                            || name.len() > 100
                            || !name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                {
                    return Err("Enter up to 15 reviewer logins or team slugs".into());
                }
                if snapshot["state"] != "open" || snapshot["draft"] == true {
                    return Err("Review requests require an open, ready PR".into());
                }
                summary.push(format!(
                    "Request reviews\nUsers: {}\nTeams: {}",
                    users.join(", "),
                    teams.join(", ")
                ));
            }
            Action::State(open) => summary.push(
                if *open {
                    "Reopen this PR"
                } else {
                    "Close this PR without merging"
                }
                .into(),
            ),
            Action::Merge(method) => {
                let mut value = snapshot.clone();
                value["mergeable_state"] = snapshot["mergeState"].clone();
                merge_allowed(&value, &get(root, format!("repos/{repo}"))?, method)?;
                summary.push(format!("{method} merge this exact head revision. GitHub enforces branch rules; no administrator bypass is requested."));
            }
            Action::Create { .. } => unreachable!(),
        }
        snapshot
    };
    Ok(Plan {
        repository: repo.into(),
        number,
        action,
        summary,
        snapshot,
    })
}
struct Temporary(std::path::PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn write(root: &Path, method: &str, endpoint: String, body: Value) -> Result<Value, String> {
    let path = std::env::temp_dir()
        .join(crate::thread_store::random_id("glass-pr-action").map_err(|e| e.to_string())?);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|e| e.to_string())?;
    let temporary = Temporary(path);
    let bytes = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    drop(file);
    request(root,vec!["api".into(),"--method".into(),method.into(),endpoint,"--input".into(),temporary.0.to_string_lossy().into_owned()])
        .map_err(|e|format!("PR action outcome uncertain: {e}. Refresh the PR before another attempt; no retry was sent."))
}
pub(crate) fn apply(root: &Path, plan: &Plan) -> Result<String, String> {
    let current = prepare(
        root,
        &plan.repository,
        plan.number,
        None,
        plan.action.clone(),
    )?;
    if current.snapshot != plan.snapshot {
        return Err(
            "PR state, metadata or branch revisions changed; review the action again".into(),
        );
    }
    let repo = &plan.repository;
    let number = plan.number.unwrap_or_default();
    let endpoint = format!("repos/{repo}/pulls/{number}");
    let result = match &plan.action {
        Action::Create {
            title,
            body,
            head,
            base,
            draft,
        } => write(
            root,
            "POST",
            format!("repos/{repo}/pulls"),
            json!({"title":title,"body":body,"head":head,"base":base,"draft":draft}),
        )?,
        Action::Edit { title, body, base } => write(
            root,
            "PATCH",
            endpoint,
            json!({"title":title,"body":body,"base":base}),
        )?,
        Action::State(open) => write(
            root,
            "PATCH",
            endpoint,
            json!({"state":if *open{"open"}else{"closed"}}),
        )?,
        Action::Reviewers { users, teams } => write(
            root,
            "POST",
            format!("{endpoint}/requested_reviewers"),
            json!({"reviewers":users,"team_reviewers":teams}),
        )?,
        Action::Draft(draft) => {
            let id = plan.snapshot["node"]
                .as_str()
                .ok_or("PR node ID unavailable")?;
            let mutation = if *draft {
                "convertPullRequestToDraft"
            } else {
                "markPullRequestReadyForReview"
            };
            let query = format!(
                "mutation($id:ID!){{{mutation}(input:{{pullRequestId:$id}}){{pullRequest{{id isDraft}}}}}}"
            );
            write(
                root,
                "POST",
                "graphql".into(),
                json!({"query":query,"variables":{"id":id}}),
            )?
        }
        Action::Merge(method) => {
            let result = write(
                root,
                "PUT",
                format!("{endpoint}/merge"),
                json!({"sha":plan.snapshot["head"],"merge_method":method}),
            )?;
            if result["merged"] != true {
                return Err(format!(
                    "GitHub did not merge this PR: {}",
                    result["message"]
                ));
            }
            result
        }
    };
    Ok(format!(
        "PR action completed{}",
        result["html_url"]
            .as_str()
            .map_or(String::new(), |url| format!(" · {url}"))
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn merge_requires_a_clean_ready_pr_and_enabled_strategy() {
        let clean = json!({"state":"open","draft":false,"merged":false,"mergeable_state":"clean"});
        let config = json!({"allow_squash_merge":true});
        assert!(merge_allowed(&clean, &config, "squash").is_ok());
        assert!(merge_allowed(&clean, &config, "merge").is_err());
        for patch in [
            json!({"draft":true}),
            json!({"mergeable_state":"blocked"}),
            json!({"state":"closed"}),
        ] {
            let mut current = clean.clone();
            for (k, v) in patch.as_object().unwrap() {
                current[k] = v.clone();
            }
            assert!(merge_allowed(&current, &config, "squash").is_err());
        }
    }
}
