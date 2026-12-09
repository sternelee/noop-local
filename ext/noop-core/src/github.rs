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

/// One CI check on a PR, normalised across the two shapes `gh` returns: a
/// CheckRun carries `status` and, once finished, `conclusion`; a StatusContext
/// carries `state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CheckRun {
    pub name: String,
    /// SUCCESS | NEUTRAL | SKIPPED | FAILURE | CANCELLED | TIMED_OUT |
    /// ACTION_REQUIRED | PENDING | EXPECTED | QUEUED | IN_PROGRESS | WAITING
    pub state: String,
}

impl CheckRun {
    fn passed(&self) -> bool {
        matches!(self.state.as_str(), "SUCCESS" | "NEUTRAL" | "SKIPPED")
    }

    /// A check that has not finished. An empty state counts as unfinished: a
    /// row we cannot read is not evidence that CI passed.
    fn unfinished(&self) -> bool {
        matches!(
            self.state.as_str(),
            "PENDING" | "EXPECTED" | "QUEUED" | "IN_PROGRESS" | "WAITING" | ""
        )
    }
}

/// What the checks say about a PR. The poller only cares whether it may wake
/// the agent yet, so this collapses the individual rows into one verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checks {
    /// The repository reports no checks at all.
    None,
    /// At least one check has not finished.
    Pending,
    /// Every check finished and at least one did not pass.
    Failing,
    /// Every check finished and all passed.
    Green,
}

impl Checks {
    pub fn label(self) -> &'static str {
        match self {
            Checks::None => "none",
            Checks::Pending => "pending",
            Checks::Failing => "failing",
            Checks::Green => "green",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PrSnapshot {
    pub title: String,
    pub updated: String,
    pub state: String,
    pub head: String,
    pub review: String,
    pub merge: String,
    /// MERGEABLE | CONFLICTING | UNKNOWN, as `gh pr view --json mergeable`.
    /// Empty when `gh` did not report it.
    pub mergeable: String,
    pub draft: bool,
    pub checks: Vec<CheckRun>,
}

impl PrSnapshot {
    /// What "changed" means for a watched PR: a new commit, a draft flip, a
    /// review decision, the merge state or the CI verdict. `updatedAt` is
    /// deliberately absent: a comment moves it, and a comment is not a reason
    /// to wake the agent.
    pub fn fingerprint(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}",
            self.head,
            self.draft,
            self.review,
            self.merge,
            self.state,
            self.checks_state().label()
        )
    }

    pub fn checks_state(&self) -> Checks {
        if self.checks.is_empty() {
            return Checks::None;
        }
        if self.checks.iter().any(CheckRun::unfinished) {
            return Checks::Pending;
        }
        if self.checks.iter().all(CheckRun::passed) {
            Checks::Green
        } else {
            Checks::Failing
        }
    }

    /// Whether the poller may start the agent for this state. A pending check
    /// is the only hard stop: the transition to green or red changes the
    /// fingerprint, so the agent runs then instead of guessing mid-run. A
    /// draft or a conflicting PR still wakes it, with that fact in the prompt,
    /// because the owner took the PR over on purpose.
    pub fn wake_ready(&self) -> bool {
        self.state == "OPEN" && self.checks_state() != Checks::Pending
    }

    /// One line the prompt and the watch note can both use.
    pub fn ci_summary(&self) -> String {
        match self.checks_state() {
            Checks::None => "no checks reported".to_owned(),
            Checks::Pending => "checks still running".to_owned(),
            Checks::Green => format!("{} checks passed", self.checks.len()),
            Checks::Failing => {
                let bad: Vec<&str> = self
                    .checks
                    .iter()
                    .filter(|check| !check.passed())
                    .map(|check| check.name.as_str())
                    .collect();
                format!("failing: {}", bad.join(", "))
            }
        }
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
/// The state of one PR, addressed by repository and number. `gh` resolves the
/// repository through the owner's login, including renamed repositories.
pub(crate) fn view(repo: &str, number: u64) -> Result<PrSnapshot, String> {
    let fields = "title,state,updatedAt,headRefOid,reviewDecision,mergeStateStatus,mergeable,isDraft,statusCheckRollup";
    let raw = gh(&[
        "pr".to_owned(),
        "view".to_owned(),
        number.to_string(),
        "--repo".to_owned(),
        repo.to_owned(),
        "--json".to_owned(),
        fields.to_owned(),
    ])?;
    parse_snapshot(&raw)
}

pub(crate) fn parse_snapshot(raw: &str) -> Result<PrSnapshot, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid gh response: {e}"))?;
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    Ok(PrSnapshot {
        title: text("title"),
        updated: text("updatedAt"),
        state: text("state"),
        head: text("headRefOid"),
        review: text("reviewDecision"),
        merge: text("mergeStateStatus"),
        mergeable: text("mergeable"),
        draft: value.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        checks: parse_checks(value.get("statusCheckRollup")),
    })
}

/// `statusCheckRollup` mixes CheckRuns and StatusContexts in one array, and
/// either may be absent. A row without a name still counts: dropping it would
/// report a failing check as green.
pub(crate) fn parse_checks(value: Option<&Value>) -> Vec<CheckRun> {
    let rows = match value.and_then(Value::as_array) {
        Some(rows) => rows,
        None => return Vec::new(),
    };
    rows.iter()
        .map(|row| {
            let name = row
                .get("name")
                .or_else(|| row.get("context"))
                .and_then(Value::as_str)
                .unwrap_or("check")
                .to_owned();
            let state = match row.get("state").and_then(Value::as_str) {
                Some(state) => state.to_owned(),
                None => match row.get("status").and_then(Value::as_str) {
                    Some("COMPLETED") => row
                        .get("conclusion")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    Some(status) => status.to_owned(),
                    None => String::new(),
                },
            };
            CheckRun { name, state }
        })
        .collect()
}

/// A review comment on a PR, through the owner's `gh` login. Approving and
/// requesting changes stay the owner's decisions and have no tool; merging
/// runs through [`merge`], and only after the owner chose it on a card.
pub(crate) fn comment(root: &std::path::Path, repo: &str, number: u64, body: &str) -> Result<String, String> {
    let repo = repo.trim();
    if !valid_repo(repo) {
        return Err(format!("not an owner/repo name: {repo}"));
    }
    let bin = crate::providers::find_cli("gh")?;
    let output = Command::new(bin)
        .args([
            "pr",
            "comment",
            &number.to_string(),
            "--repo",
            repo,
            "--body",
            body,
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run gh: {e}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    if !output.status.success() {
        let detail: String = text.trim().chars().take(2_000).collect();
        return Err(if detail.is_empty() {
            "gh pr comment failed".to_owned()
        } else {
            format!("gh pr comment failed: {detail}")
        });
    }
    Ok(format!("commented on {repo}#{number}"))
}

/// Merges a pull request through the owner's `gh` login with
/// `gh pr merge <number> --repo <repo> --<method> --match-head-commit <head>`.
/// The pinned head makes `gh` refuse when a commit landed after the one the
/// agent read. This runs once the owner chose merge on the card, never on
/// the agent's word alone.
pub(crate) fn merge(
    root: &std::path::Path,
    repo: &str,
    number: u64,
    method: &str,
    head: &str,
) -> Result<String, String> {
    let repo = repo.trim();
    if !valid_repo(repo) {
        return Err(format!("not an owner/repo name: {repo}"));
    }
    let flag = match method {
        "squash" | "merge" | "rebase" => format!("--{method}"),
        other => return Err(format!("unknown merge method: {other}")),
    };
    let bin = crate::providers::find_cli("gh")?;
    let output = Command::new(bin)
        .args([
            "pr",
            "merge",
            &number.to_string(),
            "--repo",
            repo,
            &flag,
            "--match-head-commit",
            head,
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run gh: {e}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    if !output.status.success() {
        let detail: String = text.trim().chars().take(2_000).collect();
        return Err(if detail.is_empty() {
            "gh pr merge failed".to_owned()
        } else {
            format!("gh pr merge failed: {detail}")
        });
    }
    Ok(format!(
        "merged {repo}#{number} at {} (--{method})",
        short_head(head)
    ))
}

/// The first nine characters of a commit id, the length `gh` and GitHub
/// show. A shorter head is shown as it is.
pub(crate) fn short_head(head: &str) -> String {
    head.chars().take(9).collect()
}

/// The repositories the owner lets the agent merge in, from the Settings
/// text: split on commas and whitespace, lowercased, only `owner/name`
/// shapes, each once, in the order written.
pub(crate) fn parse_merge_repos(raw: &str) -> Vec<String> {
    let mut repos: Vec<String> = Vec::new();
    for entry in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let entry = entry.trim().to_ascii_lowercase();
        if entry.is_empty() || !valid_repo(&entry) || repos.contains(&entry) {
            continue;
        }
        repos.push(entry);
    }
    repos
}

/// Everything that refuses a merge of `snapshot`, one line each, in the
/// order the owner would want to read them. Empty means nothing refuses
/// it. Pure: the agent loop and the tool both ask this before a merge, so
/// the rules live here once.
pub(crate) fn merge_refusals(allowed: &[String], repo: &str, snapshot: &PrSnapshot) -> Vec<String> {
    let mut reasons = Vec::new();
    let lower = repo.to_ascii_lowercase();
    if !allowed.contains(&lower) {
        let list = if allowed.is_empty() {
            "empty".to_owned()
        } else {
            allowed.join(", ")
        };
        reasons.push(format!(
            "{repo} is not in the owner's merge list ({list}): the owner merges it"
        ));
    }
    if snapshot.state != "OPEN" {
        reasons.push(format!("PR is {}", snapshot.state));
    }
    if snapshot.draft {
        reasons.push("PR is a draft".to_owned());
    }
    match snapshot.mergeable.as_str() {
        "CONFLICTING" => reasons.push("PR has merge conflicts".to_owned()),
        "UNKNOWN" => reasons.push(
            "GitHub is still computing mergeability: ask again on the next poll".to_owned(),
        ),
        _ => {}
    }
    if snapshot.review == "CHANGES_REQUESTED" {
        reasons.push("a review requested changes".to_owned());
    }
    if snapshot.merge == "BLOCKED" {
        reasons.push("branch protection blocks it (a required check or review is missing)".to_owned());
    }
    if snapshot.checks.is_empty() {
        reasons.push("no CI checks reported: wait, or the owner merges".to_owned());
    }
    for check in &snapshot.checks {
        if check.unfinished() {
            reasons.push(format!("{} is still running", check.name));
        } else if !check.passed() {
            reasons.push(format!("{} {}", check.name, check.state.to_ascii_lowercase()));
        }
    }
    reasons
}

/// The tool result for a merge `reasons` refuse: every reason, one per line.
pub(crate) fn merge_refusal(repo: &str, number: u64, reasons: &[String]) -> String {
    format!(
        "cannot merge {repo}#{number}:\n- {}",
        reasons.join("\n- ")
    )
}

/// `expected`, the head the agent read, must still be the PR's head. A push
/// in between is merged by nobody: the agent reads the PR again.
pub(crate) fn head_moved(expected: &str, actual: &str) -> Result<(), String> {
    if expected.eq_ignore_ascii_case(actual) {
        Ok(())
    } else {
        Err(format!(
            "the head moved from {} to {} since you read it: read the PR again",
            short_head(expected),
            short_head(actual)
        ))
    }
}

/// `owner/name`, the only shape `gh --repo` accepts. Kept strict so a model
/// cannot smuggle flags or a URL through the argument.
pub(crate) fn valid_repo(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(owner) && ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(head: &str, updated: &str, checks: Vec<CheckRun>) -> PrSnapshot {
        PrSnapshot {
            title: "Fix".to_owned(),
            updated: updated.to_owned(),
            state: "OPEN".to_owned(),
            head: head.to_owned(),
            review: "REVIEW_REQUIRED".to_owned(),
            merge: "CLEAN".to_owned(),
            mergeable: "MERGEABLE".to_owned(),
            draft: false,
            checks,
        }
    }

    fn check(name: &str, state: &str) -> CheckRun {
        CheckRun {
            name: name.to_owned(),
            state: state.to_owned(),
        }
    }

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
    fn parses_the_gh_view_shape_including_mergeability() {
        let raw = r#"{"title":"Fix login","state":"OPEN","updatedAt":"2026-01-02T03:04:05Z","headRefOid":"abc123","reviewDecision":"CHANGES_REQUESTED","mergeStateStatus":"BLOCKED","mergeable":"CONFLICTING","isDraft":true,"statusCheckRollup":[{"name":"ci","status":"COMPLETED","conclusion":"SUCCESS"}]}"#;
        let snapshot = parse_snapshot(raw).unwrap();
        assert_eq!(snapshot.title, "Fix login");
        assert_eq!(snapshot.state, "OPEN");
        assert_eq!(snapshot.head, "abc123");
        assert_eq!(snapshot.review, "CHANGES_REQUESTED");
        assert_eq!(snapshot.merge, "BLOCKED");
        assert_eq!(snapshot.mergeable, "CONFLICTING");
        assert!(snapshot.draft);
        assert_eq!(snapshot.checks, vec![check("ci", "SUCCESS")]);

        // A `gh` that does not report `mergeable` is not treated as
        // conflicting: the field is empty and says nothing.
        let bare = parse_snapshot(r#"{"title":"Fix","state":"OPEN"}"#).unwrap();
        assert_eq!(bare.mergeable, "");
        assert!(!bare.draft);
        assert!(bare.checks.is_empty());
    }

    #[test]
    fn a_new_commit_changes_the_fingerprint() {
        let base = snapshot("aaa", "2026-01-02T03:04:05Z", vec![check("build", "SUCCESS")]);
        let mut next = base.clone();
        assert_eq!(base.fingerprint(), next.fingerprint());
        next.head = "bbb".to_owned();
        assert_ne!(base.fingerprint(), next.fingerprint());
    }

    #[test]
    fn a_comment_does_not_change_the_fingerprint() {
        // `updatedAt` moves on any comment; the agent must not be woken by one.
        let base = snapshot("aaa", "2026-01-02T03:04:05Z", vec![check("build", "SUCCESS")]);
        let later = snapshot("aaa", "2026-01-05T09:09:09Z", vec![check("build", "SUCCESS")]);
        assert_eq!(base.fingerprint(), later.fingerprint());
    }

    #[test]
    fn a_ci_verdict_change_changes_the_fingerprint() {
        let pending = snapshot("aaa", "t", vec![check("build", "IN_PROGRESS")]);
        let green = snapshot("aaa", "t", vec![check("build", "SUCCESS")]);
        assert_ne!(pending.fingerprint(), green.fingerprint());
    }

    #[test]
    fn reads_both_check_shapes_and_keeps_an_unreadable_row() {
        let raw = serde_json::json!([
            {"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS"},
            {"__typename": "StatusContext", "context": "ci/test", "state": "FAILURE"},
            {"__typename": "CheckRun", "status": "IN_PROGRESS"}
        ]);
        let checks = parse_checks(Some(&raw));
        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0].name, "build");
        assert_eq!(checks[0].state, "SUCCESS");
        assert_eq!(checks[1].name, "ci/test");
        assert_eq!(checks[1].state, "FAILURE");
        // No name and no conclusion: still a row, and unfinished, not green.
        assert_eq!(checks[2].name, "check");
        assert_eq!(checks[2].state, "IN_PROGRESS");
    }

    #[test]
    fn a_missing_rollup_is_no_checks_not_green() {
        assert_eq!(parse_checks(None).len(), 0);
        let none = snapshot("aaa", "t", Vec::new());
        assert_eq!(none.checks_state(), Checks::None);
        // No CI at all still wakes the agent: otherwise a repo without checks
        // would never be handled.
        assert!(none.wake_ready());
    }

    #[test]
    fn a_running_check_holds_the_wake() {
        let running = snapshot(
            "aaa",
            "t",
            vec![check("build", "SUCCESS"), check("test", "IN_PROGRESS")],
        );
        assert_eq!(running.checks_state(), Checks::Pending);
        assert!(!running.wake_ready());
        assert_eq!(running.ci_summary(), "checks still running");
    }

    #[test]
    fn a_failing_check_wakes_the_agent_and_names_itself() {
        let failing = snapshot(
            "aaa",
            "t",
            vec![check("build", "SUCCESS"), check("test", "FAILURE")],
        );
        assert_eq!(failing.checks_state(), Checks::Failing);
        assert!(failing.wake_ready());
        assert_eq!(failing.ci_summary(), "failing: test");
    }

    #[test]
    fn neutral_and_skipped_checks_count_as_green() {
        let green = snapshot(
            "aaa",
            "t",
            vec![
                check("build", "SUCCESS"),
                check("lint", "NEUTRAL"),
                check("docs", "SKIPPED"),
            ],
        );
        assert_eq!(green.checks_state(), Checks::Green);
        assert_eq!(green.ci_summary(), "3 checks passed");
    }

    #[test]
    fn a_closed_pr_never_wakes() {
        let mut closed = snapshot("aaa", "t", vec![check("build", "SUCCESS")]);
        closed.state = "MERGED".to_owned();
        assert!(!closed.wake_ready());
    }

    #[test]
    fn a_draft_still_wakes_because_the_owner_took_it_over() {
        let mut draft = snapshot("aaa", "t", vec![check("build", "SUCCESS")]);
        draft.draft = true;
        assert!(draft.wake_ready());
        // ...but a draft flip is a change the agent should see.
        let ready = snapshot("aaa", "t", vec![check("build", "SUCCESS")]);
        assert_ne!(draft.fingerprint(), ready.fingerprint());
    }

    #[test]
    fn repo_names_are_strict() {
        assert!(valid_repo("acme/app"));
        assert!(valid_repo("acme/app.js"));
        assert!(!valid_repo("acme"));
        assert!(!valid_repo("acme/app/extra"));
        assert!(!valid_repo("--repo"));
        assert!(!valid_repo("acme/app --draft"));
        assert!(!valid_repo(""));
    }

    fn listed() -> Vec<String> {
        parse_merge_repos("acme/app, other/team-app")
    }

    #[test]
    fn merge_is_allowed_for_a_green_listed_pr() {
        let green = snapshot(
            "abc123def456789",
            "t",
            vec![check("build", "SUCCESS"), check("lint", "NEUTRAL")],
        );
        assert!(merge_refusals(&listed(), "acme/app", &green).is_empty());
        // The owner's list is lowercased, so the match ignores case.
        assert!(merge_refusals(&listed(), "ACME/App", &green).is_empty());
    }

    #[test]
    fn merge_is_refused_for_one_reason_at_a_time() {
        let green = snapshot("abc123def456789", "t", vec![check("build", "SUCCESS")]);
        let cases: Vec<(&str, PrSnapshot, &str)> = vec![
            (
                "not listed",
                green.clone(),
                "other/repo is not in the owner's merge list (acme/app): the owner merges it",
            ),
            (
                "empty list",
                green.clone(),
                "acme/app is not in the owner's merge list (empty): the owner merges it",
            ),
            (
                "merged",
                PrSnapshot {
                    state: "MERGED".to_owned(),
                    ..green.clone()
                },
                "PR is MERGED",
            ),
            (
                "draft",
                PrSnapshot {
                    draft: true,
                    ..green.clone()
                },
                "PR is a draft",
            ),
            (
                "conflict",
                PrSnapshot {
                    mergeable: "CONFLICTING".to_owned(),
                    ..green.clone()
                },
                "PR has merge conflicts",
            ),
            (
                "unknown",
                PrSnapshot {
                    mergeable: "UNKNOWN".to_owned(),
                    ..green.clone()
                },
                "GitHub is still computing mergeability: ask again on the next poll",
            ),
            (
                "changes requested",
                PrSnapshot {
                    review: "CHANGES_REQUESTED".to_owned(),
                    ..green.clone()
                },
                "a review requested changes",
            ),
            (
                "blocked",
                PrSnapshot {
                    merge: "BLOCKED".to_owned(),
                    ..green.clone()
                },
                "branch protection blocks it (a required check or review is missing)",
            ),
            (
                "no checks",
                snapshot("abc123def456789", "t", Vec::new()),
                "no CI checks reported: wait, or the owner merges",
            ),
            (
                "running",
                snapshot(
                    "abc123def456789",
                    "t",
                    vec![check("build", "SUCCESS"), check("test", "IN_PROGRESS")],
                ),
                "test is still running",
            ),
            (
                "failing",
                snapshot(
                    "abc123def456789",
                    "t",
                    vec![check("build", "SUCCESS"), check("ci", "FAILURE")],
                ),
                "ci failure",
            ),
        ];
        for (label, case, expected) in cases {
            let allowed = if label == "not listed" {
                parse_merge_repos("acme/app")
            } else if label == "empty list" {
                Vec::new()
            } else {
                listed()
            };
            let repo = if label == "not listed" { "other/repo" } else { "acme/app" };
            assert_eq!(
                merge_refusals(&allowed, repo, &case),
                vec![expected.to_owned()],
                "{label}"
            );
        }
    }

    #[test]
    fn merge_refusals_list_every_reason_in_order() {
        let mut bad = snapshot(
            "abc123def456789",
            "t",
            vec![check("build", "FAILURE"), check("test", "QUEUED")],
        );
        bad.draft = true;
        assert_eq!(
            merge_refusals(&parse_merge_repos("team/x"), "acme/app", &bad),
            vec![
                "acme/app is not in the owner's merge list (team/x): the owner merges it".to_owned(),
                "PR is a draft".to_owned(),
                "build failure".to_owned(),
                "test is still running".to_owned(),
            ]
        );
        assert_eq!(
            merge_refusal("acme/app", 42, &["a".to_owned(), "b".to_owned()]),
            "cannot merge acme/app#42:\n- a\n- b"
        );
    }

    #[test]
    fn merge_repo_list_is_split_lowercased_filtered_and_deduped() {
        assert!(parse_merge_repos("").is_empty());
        assert!(parse_merge_repos("  \n, \n").is_empty());
        assert_eq!(
            parse_merge_repos("ACME/App, foo/bar\nacme/app"),
            vec!["acme/app".to_owned(), "foo/bar".to_owned()]
        );
        // Only `owner/name` shapes: a bare name, a flag, a third path
        // component or a URL is dropped, the valid entries around it kept.
        assert_eq!(
            parse_merge_repos("acme\n--repo acme/app/extra https://x/y\nb/c.d_e-f"),
            vec!["b/c.d_e-f".to_owned()]
        );
    }

    #[test]
    fn merge_is_pinned_to_the_head_the_agent_read() {
        assert_eq!(head_moved("ABC123", "abc123"), Ok(()));
        assert_eq!(
            head_moved("abc123def", "fff9000abc").unwrap_err(),
            "the head moved from abc123def to fff9000ab since you read it: read the PR again"
        );
        // A short head is shown whole, never cut into a shorter one.
        assert_eq!(short_head("abc"), "abc");
        assert_eq!(short_head("abc123def456"), "abc123def");
    }
}
