//! Read-only GitHub access through the owner's `gh` login. The app never keeps
//! a GitHub token: `gh` already has one, exactly like the shell would.

use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PrItem {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub updated: String,
    pub draft: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PrSnapshot {
    pub title: String,
    pub updated: String,
    pub state: String,
    pub head: String,
    pub review: String,
    pub merge: String,
}

impl PrSnapshot {
    /// What "changed" means for a watched PR: a new commit, title, review
    /// decision or merge state. Comments move `updatedAt`, so a comment also
    /// wakes the agent.
    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.updated, self.head, self.review, self.merge, self.state
        )
    }
}

fn gh(args: &[String]) -> Result<String, String> {
    let bin = crate::providers::find_cli("gh")?;
    let output = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run gh: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr.trim().chars().take(1_500).collect();
        return Err(if detail.is_empty() {
            "gh failed".to_owned()
        } else {
            format!("gh failed: {detail}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Open PRs where the owner is a requested reviewer, across every repository
/// `gh` can see. This is the inbox; nothing here is watched yet.
pub(crate) fn inbox() -> Result<Vec<PrItem>, String> {
    let fields = "number,title,url,repository,updatedAt,isDraft";
    let raw = gh(&[
        "search".to_owned(),
        "prs".to_owned(),
        "--review-requested=@me".to_owned(),
        "--state=open".to_owned(),
        "--limit=50".to_owned(),
        "--json".to_owned(),
        fields.to_owned(),
    ])?;
    parse_inbox(&raw)
}

pub(crate) fn parse_inbox(raw: &str) -> Result<Vec<PrItem>, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid gh response: {e}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "gh returned no PR list".to_owned())?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let repo = row
                .get("repository")?
                .get("nameWithOwner")?
                .as_str()?
                .to_owned();
            Some(PrItem {
                repo,
                number: row.get("number")?.as_u64()?,
                title: row.get("title")?.as_str()?.to_owned(),
                url: row.get("url")?.as_str()?.to_owned(),
                updated: row
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                draft: row.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect())
}

/// The state of one PR, addressed by repository and number. `gh` resolves the
/// repository through the owner's login, including renamed repositories.
pub(crate) fn view(repo: &str, number: u64) -> Result<PrSnapshot, String> {
    let fields = "title,state,updatedAt,headRefOid,reviewDecision,mergeStateStatus";
    let raw = gh(&[
        "pr".to_owned(),
        "view".to_owned(),
        number.to_string(),
        "--repo".to_owned(),
        repo.to_owned(),
        "--json".to_owned(),
        fields.to_owned(),
    ])?;
    let value: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid gh response: {e}"))?;
    Ok(PrSnapshot {
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        updated: value
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        state: value
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        head: value
            .get("headRefOid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        review: value
            .get("reviewDecision")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        merge: value
            .get("mergeStateStatus")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_gh_search_shape_and_skips_broken_rows() {
        let raw = r#"[
            {"isDraft":false,"number":42,"repository":{"nameWithOwner":"acme/app"},"title":"Fix login","updatedAt":"2026-01-02T03:04:05Z","url":"https://github.com/acme/app/pull/42"},
            {"number":43}
        ]"#;
        let list = parse_inbox(raw).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].repo, "acme/app");
        assert_eq!(list[0].number, 42);
        assert_eq!(list[0].title, "Fix login");
    }

    #[test]
    fn a_new_commit_changes_the_fingerprint() {
        let base = PrSnapshot {
            title: "Fix".to_owned(),
            updated: "2026-01-02T03:04:05Z".to_owned(),
            state: "OPEN".to_owned(),
            head: "aaa".to_owned(),
            review: "REVIEW_REQUIRED".to_owned(),
            merge: "CLEAN".to_owned(),
        };
        let mut next = base.clone();
        assert_eq!(base.fingerprint(), next.fingerprint());
        next.head = "bbb".to_owned();
        assert_ne!(base.fingerprint(), next.fingerprint());
    }
}
