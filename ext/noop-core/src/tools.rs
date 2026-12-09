//! The local tools the model may ask for, and the strict text protocol that
//! asks for them.
//!
//! Providers differ in how they expose native function calling, and a local
//! app should work with all of them. The model is therefore told to answer with
//! one fenced `tool` block; the core parses it, runs the tool and sends the
//! result back as a `tool` message. Read-only tools run at once; writes and
//! shell commands wait for the owner's approval in the UI.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::Settings;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolCall {
    pub tool: String,
    pub args: Value,
}

/// What the model is told about tools. Kept short: every provider pays for it
/// on every request.
pub(crate) fn instructions() -> &'static str {
    r#"You can use one local tool per reply. To use a tool, reply with only this block:

```tool
{"tool":"read_file","args":{"path":"README.md"}}
```

Tools:
- read_file {"path": "..."}: read a UTF-8 text file inside the workspace.
- list_files {"path": "..."}: list a directory inside the workspace.
- write_file {"path": "...", "content": "..."}: create or replace a file. The owner must approve it.
- run_shell {"command": "...", "cwd": "..."}: run a shell command in the workspace. The owner must approve it.
- open_pull_request {"title": "...", "body": "...", "base": "...", "draft": false}: open a GitHub pull request from the current branch with the `gh` CLI. The owner must approve it.
- pr_comment {"repo": "owner/name", "number": 42, "body": "..."}: post a review comment on a pull request with the `gh` CLI. The owner must approve it. Use it for your verdict on a PR; approving and requesting changes are the owner's decisions and have no tool.
- merge_pull_request {"repo": "owner/name", "number": 42, "head": "<the headRefOid you reviewed>", "method": "squash"}: merge a pull request with the `gh` CLI. Raises a card the owner decides on; choosing merge runs it, only in repos the owner listed, only when nothing refuses it (open, not a draft, no conflicts, no changes requested, branch protection satisfied, every check green) and only at the head you reviewed. If it is refused, report why and stop: you are woken when CI changes.
- ask_user {"question": "Merge acme/app#42 now?", "summary": "the facts the owner needs to decide", "options": [{"id": "A", "label": "Merge now (squash)"}, {"id": "B", "label": "Wait for Dan's review"}], "recommend": "A"}: ask the owner something only they can decide (merging, a product call, money). The card waits for their choice and it comes back as the tool result. Do every part that does not depend on the answer first; use it instead of a plain-text question when the work stops on the answer.
- youtrack_issue {"id": "WATI-123"}: read a YouTrack ticket (description, fields, comments).
- youtrack_search {"query": "..."}: search YouTrack tickets with a query.
- youtrack_comment {"id": "WATI-123", "text": "..."}: comment on a YouTrack ticket. The owner must approve it.
- youtrack_state {"id": "WATI-123", "state": "2.2 Code Review"}: move a YouTrack ticket to another state. The owner must approve it.

After a tool runs, its result is sent back and you are asked again. Use another tool block if needed, otherwise answer the owner in plain text. One tool per reply; never invent a tool result."#
}

pub(crate) fn needs_approval(call: &ToolCall) -> bool {
    matches!(
        call.tool.as_str(),
        "write_file" | "run_shell" | "open_pull_request" | "pr_comment"
            | "youtrack_comment" | "youtrack_state"
    )
}

pub(crate) fn summary(call: &ToolCall) -> String {
    match call.tool.as_str() {
        "write_file" => {
            let path = arg(call, "path").unwrap_or("?");
            let bytes = arg(call, "content").map(str::len).unwrap_or(0);
            format!("write_file · {path} · {bytes} bytes")
        }
        "run_shell" => {
            let command = arg(call, "command").unwrap_or("?");
            let cwd = arg(call, "cwd")
                .filter(|cwd| !cwd.trim().is_empty())
                .unwrap_or(".");
            format!("run_shell · {command} · cwd {cwd}")
        }
        "open_pull_request" => {
            format!("open_pull_request · {}", arg(call, "title").unwrap_or("?"))
        }
        "pr_comment" => {
            let repo = arg(call, "repo").unwrap_or("?");
            let number = call
                .args
                .get("number")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".to_owned());
            let body: String = arg(call, "body").unwrap_or("").chars().take(80).collect();
            format!("pr_comment · {repo}#{number} · {body}…")
        }
        "merge_pull_request" => {
            let repo = arg(call, "repo").unwrap_or("?");
            let number = call
                .args
                .get("number")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "?".to_owned());
            let head = crate::github::short_head(arg(call, "head").unwrap_or("?"));
            format!("merge_pull_request · {repo}#{number} · {head}")
        }
        "youtrack_comment" => {
            let id = arg(call, "id").unwrap_or("?");
            let text: String = arg(call, "text").unwrap_or("").chars().take(80).collect();
            format!("youtrack_comment · {id} · {text}…")
        }
        "youtrack_state" => {
            let id = arg(call, "id").unwrap_or("?");
            let state = arg(call, "state").unwrap_or("?");
            format!("youtrack_state · {id} · {state}")
        }
        "ask_user" => {
            let question = arg(call, "question").unwrap_or("?").trim();
            format!("ask_user · {question}")
        }
        "youtrack_issue" => format!("youtrack_issue · {}", arg(call, "id").unwrap_or("?")),
        "youtrack_search" => format!("youtrack_search · {}", arg(call, "query").unwrap_or("?")),
        "read_file" => format!("read_file · {}", arg(call, "path").unwrap_or("?")),
        "list_files" => format!("list_files · {}", arg(call, "path").unwrap_or(".")),
        other => other.to_owned(),
    }
}

/// A question the model puts to the owner with `ask_user`. The owner picks
/// an option or answers in their own words, and that answer is the tool
/// result. Unlike an approval nothing runs afterwards: the run continues
/// with the answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Question {
    pub question: String,
    pub summary: String,
    /// `(id, label)` pairs, 2 to 6 of them.
    pub options: Vec<(String, String)>,
    /// The id the model recommends, if any. Always one of `options`.
    pub recommendation: Option<String>,
}

/// Validates an `ask_user` call: a question of 1 to 300 characters, an
/// optional summary of at most 4000, 2 to 6 options with short unique ids
/// and non-empty labels, and an optional `recommend` that names one of
/// them. The error says what is wrong so the model can ask again.
pub(crate) fn question(call: &ToolCall) -> Result<Question, String> {
    let question = arg(call, "question")
        .map(str::trim)
        .filter(|question| !question.is_empty())
        .ok_or_else(|| "ask_user needs a question".to_owned())?;
    let length = question.chars().count();
    if length > 300 {
        return Err(format!(
            "ask_user question is {length} characters; the limit is 300"
        ));
    }
    let summary = arg(call, "summary").unwrap_or("").trim().to_owned();
    let length = summary.chars().count();
    if length > 4_000 {
        return Err(format!(
            "ask_user summary is {length} characters; the limit is 4000"
        ));
    }
    let raw = call
        .args
        .get("options")
        .and_then(Value::as_array)
        .ok_or_else(|| "ask_user needs an options array of 2 to 6 {id, label} objects".to_owned())?;
    if raw.len() < 2 {
        return Err(format!(
            "ask_user needs at least 2 options, got {}",
            raw.len()
        ));
    }
    if raw.len() > 6 {
        return Err(format!(
            "ask_user takes at most 6 options, got {}",
            raw.len()
        ));
    }
    let mut options: Vec<(String, String)> = Vec::with_capacity(raw.len());
    for (index, option) in raw.iter().enumerate() {
        let id = option
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("ask_user option {} needs an id", index + 1))?;
        let length = id.chars().count();
        if length > 12 {
            return Err(format!(
                "ask_user option id {id:?} is {length} characters; the limit is 12"
            ));
        }
        if id.chars().any(char::is_whitespace) {
            return Err(format!(
                "ask_user option id {id:?} must not contain whitespace"
            ));
        }
        if options
            .iter()
            .any(|(seen, _)| seen.eq_ignore_ascii_case(id))
        {
            return Err(format!("ask_user option id {id:?} is used twice"));
        }
        let label = option
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .ok_or_else(|| format!("ask_user option {id:?} needs a label"))?;
        let length = label.chars().count();
        if length > 200 {
            return Err(format!(
                "ask_user option {id:?} label is {length} characters; the limit is 200"
            ));
        }
        options.push((id.to_owned(), label.to_owned()));
    }
    let recommendation = match call.args.get("recommend") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let value = value.trim();
            if value.is_empty() {
                None
            } else {
                match options
                    .iter()
                    .find(|(id, _)| id.eq_ignore_ascii_case(value))
                {
                    Some((id, _)) => Some(id.clone()),
                    None => {
                        let ids = options
                            .iter()
                            .map(|(id, _)| id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(format!(
                            "ask_user recommend {value:?} is not one of the option ids: {ids}"
                        ));
                    }
                }
            }
        }
        Some(_) => return Err("ask_user recommend must be an option id".to_owned()),
    };
    Ok(Question {
        question: question.to_owned(),
        summary,
        options,
        recommendation,
    })
}

/// Splits a model reply into the text to show and, when present, the tool it
/// asked for. The block is removed from the text shown to the owner.
pub(crate) fn parse(reply: &str) -> (String, Option<ToolCall>) {
    let mut text = reply.to_owned();
    for (start, end, content) in blocks(reply) {
        let body = content
            .split_once('\n')
            .map(|(_, body)| body)
            .unwrap_or(content);
        if let Some(call) = object(body).or_else(|| object(content)) {
            text.replace_range(start..end, "");
            return (text.trim().to_owned(), Some(call));
        }
    }
    if let Some(call) = object(reply) {
        return (String::new(), Some(call));
    }
    (reply.trim().to_owned(), None)
}

/// The `(start, end, content)` of every fenced block.
fn blocks(text: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(found) = text[at..].find("```") {
        let start = at + found;
        let content_start = start + 3;
        let Some(close) = text[content_start..].find("```") else {
            break;
        };
        let end = content_start + close + 3;
        out.push((start, end, &text[content_start..content_start + close]));
        at = end;
    }
    out
}

fn object(text: &str) -> Option<ToolCall> {
    let text = text.trim();
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    let value: Value = serde_json::from_str(&text[start..=end]).ok()?;
    let tool = value.get("tool")?.as_str()?.trim();
    if tool.is_empty() {
        return None;
    }
    Some(ToolCall {
        tool: tool.to_owned(),
        args: value
            .get("args")
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default())),
    })
}

fn arg<'a>(call: &'a ToolCall, name: &str) -> Option<&'a str> {
    call.args.get(name).and_then(Value::as_str)
}

pub(crate) fn workspace(settings: &Settings) -> PathBuf {
    let path = settings.workspace.trim();
    if path.is_empty() {
        crate::home_dir().join("NoopLocal")
    } else {
        PathBuf::from(path)
    }
}

pub(crate) fn execute(settings: &Settings, call: &ToolCall) -> Result<String, String> {
    let root = workspace(settings);
    fs::create_dir_all(&root)
        .map_err(|e| format!("cannot create workspace {}: {e}", root.display()))?;
    match call.tool.as_str() {
        "read_file" => read_file(&root, arg(call, "path").unwrap_or("")),
        "list_files" => list_files(&root, arg(call, "path").unwrap_or(".")),
        "write_file" => write_file(&root, call),
        "run_shell" => run_shell(&root, call),
        "open_pull_request" => open_pull_request(&root, call),
        "pr_comment" => pr_comment(&root, call),
        "merge_pull_request" => merge_pull_request(&root, settings, call),
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Whether this call is one of the YouTrack tools, which make async HTTP
/// requests and are awaited by the core instead of run on the blocking pool.
pub(crate) fn is_youtrack(call: &ToolCall) -> bool {
    matches!(
        call.tool.as_str(),
        "youtrack_issue" | "youtrack_search" | "youtrack_comment" | "youtrack_state"
    )
}

/// Runs a YouTrack tool. Reads run at once; the core asks the owner before
/// calling this for `youtrack_comment` and `youtrack_state`.
pub(crate) async fn execute_youtrack(
    settings: &Settings,
    call: &ToolCall,
) -> Result<String, String> {
    match call.tool.as_str() {
        "youtrack_issue" => {
            let id = arg(call, "id").ok_or_else(|| "youtrack_issue needs an id".to_owned())?;
            crate::youtrack::issue(settings, id).await
        }
        "youtrack_search" => {
            let query = arg(call, "query")
                .ok_or_else(|| "youtrack_search needs a query".to_owned())?;
            let tickets = crate::youtrack::search(settings, query).await?;
            Ok(render_tickets(&tickets))
        }
        "youtrack_comment" => {
            let id = arg(call, "id").ok_or_else(|| "youtrack_comment needs an id".to_owned())?;
            let text = arg(call, "text").ok_or_else(|| "youtrack_comment needs text".to_owned())?;
            crate::youtrack::comment(settings, id, text).await
        }
        "youtrack_state" => {
            let id = arg(call, "id").ok_or_else(|| "youtrack_state needs an id".to_owned())?;
            let state = arg(call, "state").ok_or_else(|| "youtrack_state needs a state".to_owned())?;
            crate::youtrack::set_state(settings, id, state).await
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// A search result as one line per ticket, for the model.
fn render_tickets(tickets: &[crate::youtrack::Ticket]) -> String {
    if tickets.is_empty() {
        return "(no tickets)".to_owned();
    }
    truncate(
        tickets
            .iter()
            .map(|ticket| {
                format!(
                    "{} · {} [{}] · {}",
                    ticket.id, ticket.summary, ticket.state, ticket.url
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        8_000,
    )
}
fn read_file(root: &Path, path: &str) -> Result<String, String> {
    let full = resolve(root, path, false)?;
    let bytes = fs::read(&full).map_err(|e| format!("cannot read {}: {e}", full.display()))?;
    let text =
        String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", full.display()))?;
    Ok(truncate(text, 64_000))
}

fn list_files(root: &Path, path: &str) -> Result<String, String> {
    let full = resolve(root, path, false)?;
    let mut entries = fs::read_dir(&full)
        .map_err(|e| format!("cannot list {}: {e}", full.display()))?
        .filter_map(Result::ok)
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect::<Vec<_>>();
    entries.sort();
    if entries.is_empty() {
        return Ok("(empty)".to_owned());
    }
    let total = entries.len();
    entries.truncate(200);
    let mut out = entries.join("\n");
    if total > 200 {
        out.push_str(&format!("\n… {} more", total - 200));
    }
    Ok(out)
}

fn write_file(root: &Path, call: &ToolCall) -> Result<String, String> {
    let path = arg(call, "path").unwrap_or("");
    let content = arg(call, "content").ok_or_else(|| "write_file needs content".to_owned())?;
    let full = resolve(root, path, true)?;
    fs::write(&full, content).map_err(|e| format!("cannot write {}: {e}", full.display()))?;
    Ok(format!("wrote {} bytes to {path}", content.len()))
}

/// The first GitHub pull-request URL in text, with common trailing
/// punctuation removed. `gh pr create` prints one on success.
pub(crate) fn pull_request_url(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|word| {
        let url = word.trim_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\''
            )
        });
        if url.starts_with("https://github.com/") && url.contains("/pull/") {
            Some(url.to_owned())
        } else {
            None
        }
    })
}

fn open_pull_request(root: &Path, call: &ToolCall) -> Result<String, String> {
    let title = arg(call, "title")
        .filter(|title| !title.trim().is_empty())
        .ok_or_else(|| "open_pull_request needs a title".to_owned())?;
    let body = arg(call, "body").unwrap_or("");
    let base = arg(call, "base").unwrap_or("");
    let draft = call
        .args
        .get("draft")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let gh = crate::providers::find_cli("gh")?;
    let mut command = Command::new(gh);
    command.args(["pr", "create", "--title", title, "--body", body]);
    if !base.trim().is_empty() {
        command.arg("--base").arg(base.trim());
    }
    if draft {
        command.arg("--draft");
    }
    let output = command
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
        let detail = truncate(text.trim().to_owned(), 2_000);
        return Err(if detail.is_empty() {
            "gh pr create failed".to_owned()
        } else {
            format!("gh pr create failed: {detail}")
        });
    }
    if let Some(url) = pull_request_url(&text) {
        return Ok(format!("opened pull request {url}"));
    }
    Ok(truncate(text.trim().to_owned(), 2_000))
}

/// Posts a review comment on a pull request. Approving and requesting
/// changes stay the owner's decisions, so there is no tool for them;
/// merging runs only through `merge_pull_request` and its card.
fn pr_comment(root: &Path, call: &ToolCall) -> Result<String, String> {
    let repo = arg(call, "repo")
        .map(|repo| repo.trim().to_owned())
        .filter(|repo| !repo.is_empty())
        .ok_or_else(|| "pr_comment needs a repo as owner/name".to_owned())?;
    let number = call
        .args
        .get("number")
        .and_then(Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or_else(|| "pr_comment needs a PR number".to_owned())?;
    let body = arg(call, "body").unwrap_or("");
    if body.trim().is_empty() {
        return Err("pr_comment needs a body".to_owned());
    }
    crate::github::comment(root, &repo, number, body)
}

/// The arguments of a `merge_pull_request` call, checked once.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MergeArgs {
    pub repo: String,
    pub number: u64,
    /// The head commit the agent read: 4 to 40 hex characters (a short id
    /// or a full one), any case.
    pub head: String,
    /// squash | merge | rebase
    pub method: String,
}

/// Validates a `merge_pull_request` call: the repository as `owner/name`,
/// a PR number, the head the agent reviewed and the merge method (`squash`
/// unless given). The same check runs when the card is raised and again
/// when the owner chose merge, so a malformed call never reaches `gh`.
pub(crate) fn merge_args(call: &ToolCall) -> Result<MergeArgs, String> {
    let repo = arg(call, "repo")
        .map(str::trim)
        .filter(|repo| !repo.is_empty())
        .ok_or_else(|| "merge_pull_request needs a repo as owner/name".to_owned())?;
    if !crate::github::valid_repo(repo) {
        return Err(format!("not an owner/repo name: {repo}"));
    }
    let number = call
        .args
        .get("number")
        .and_then(Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or_else(|| "merge_pull_request needs a PR number".to_owned())?;
    let head = arg(call, "head")
        .map(str::trim)
        .filter(|head| !head.is_empty())
        .ok_or_else(|| "merge_pull_request needs the head commit you reviewed".to_owned())?;
    if !(4..=40).contains(&head.len()) || !head.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "merge_pull_request head must be 4 to 40 hex characters, got {head:?}"
        ));
    }
    let method = match arg(call, "method").map(str::trim) {
        None | Some("") => "squash".to_owned(),
        Some(method) if matches!(method.to_ascii_lowercase().as_str(), "squash" | "merge" | "rebase") => {
            method.to_ascii_lowercase()
        }
        Some(other) => {
            return Err(format!(
                "merge_pull_request method must be squash, merge or rebase, not {other:?}"
            ))
        }
    };
    Ok(MergeArgs {
        repo: repo.to_owned(),
        number,
        head: head.to_owned(),
        method,
    })
}

/// Merges a pull request after the owner chose merge on the card. Every
/// guard runs again here, right before `gh`: the repository is listed,
/// nothing refuses the merge and the head is still the one on the card.
fn merge_pull_request(root: &Path, settings: &Settings, call: &ToolCall) -> Result<String, String> {
    let args = merge_args(call)?;
    let snapshot = crate::github::view(&args.repo, args.number)?;
    let allowed = crate::github::parse_merge_repos(&settings.merge_repos);
    let refusals = crate::github::merge_refusals(&allowed, &args.repo, &snapshot);
    if !refusals.is_empty() {
        return Err(crate::github::merge_refusal(&args.repo, args.number, &refusals));
    }
    crate::github::head_moved(&args.head, &snapshot.head)?;
    crate::github::merge(root, &args.repo, args.number, &args.method, &snapshot.head)
}

fn run_shell(root: &Path, call: &ToolCall) -> Result<String, String> {
    let command = arg(call, "command")
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| "run_shell needs a command".to_owned())?;
    let cwd = match arg(call, "cwd").filter(|c| !c.trim().is_empty()) {
        Some(cwd) => resolve(root, cwd, false)?,
        None => root.to_path_buf(),
    };
    #[cfg(windows)]
    let mut child = {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    };
    #[cfg(not(windows))]
    let mut child = {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    let output = child
        .current_dir(&cwd)
        .output()
        .map_err(|e| format!("cannot run the command: {e}"))?;
    let mut text = String::new();
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    if !output.stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    if text.trim().is_empty() {
        text = "(no output)".to_owned();
    }
    let status = output
        .status
        .code()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "signal".to_owned());
    Ok(truncate(format!("exit {status}\n{text}"), 16_000))
}

fn truncate(mut text: String, limit: usize) -> String {
    if text.chars().count() > limit {
        text = text.chars().take(limit).collect::<String>();
        text.push_str("\n… (truncated)");
    }
    text
}

/// Resolves a path inside the workspace, refusing anything that escapes it
/// through `..`, an absolute path or a symlink. The workspace itself may not
/// exist yet for a write; its parents are created only when `create_parent` is
/// set.
fn resolve(root: &Path, path: &str, create_parent: bool) -> Result<PathBuf, String> {
    let root = fs::canonicalize(root)
        .map_err(|e| format!("cannot open workspace {}: {e}", root.display()))?;
    if path.trim().is_empty() {
        return Err("a path is required".to_owned());
    }
    let candidate = clean(if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    });
    if !candidate.starts_with(&root) {
        return Err(format!("path escapes the workspace: {path}"));
    }
    if candidate == root {
        return Ok(root);
    }
    let parent = candidate.parent().unwrap_or(&root);
    if create_parent {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let parent =
        fs::canonicalize(parent).map_err(|e| format!("cannot open {}: {e}", parent.display()))?;
    if !parent.starts_with(&root) {
        return Err(format!("path escapes the workspace: {path}"));
    }
    let full = parent.join(
        candidate
            .file_name()
            .ok_or_else(|| format!("invalid path: {path}"))?,
    );
    if full.exists() {
        let real =
            fs::canonicalize(&full).map_err(|e| format!("cannot open {}: {e}", full.display()))?;
        if !real.starts_with(&root) {
            return Err(format!("path escapes the workspace through a link: {path}"));
        }
    }
    Ok(full)
}

fn clean(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "noop-tools-{name}-{}-{}",
            std::process::id(),
            crate::now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn settings(workspace: &Path) -> Settings {
        Settings {
            workspace: workspace.display().to_string(),
            ..Settings::default()
        }
    }

    fn call(tool: &str, args: Value) -> ToolCall {
        ToolCall {
            tool: tool.to_owned(),
            args,
        }
    }

    #[test]
    fn parses_a_fenced_tool_block() {
        let reply = "I will look.\n\n```tool\n{\"tool\":\"read_file\",\"args\":{\"path\":\"a.txt\"}}\n```\n";
        let (text, call) = parse(reply);
        assert_eq!(text, "I will look.");
        assert_eq!(call.unwrap().tool, "read_file");
    }

    #[test]
    fn parses_a_bare_object() {
        let (text, call) = parse(r#"{"tool":"list_files","args":{"path":"."}}"#);
        assert_eq!(text, "");
        assert_eq!(call.unwrap().tool, "list_files");
    }

    #[test]
    fn writes_reads_and_lists() {
        let dir = temp_dir("files");
        let settings = settings(&dir);
        execute(
            &settings,
            &call(
                "write_file",
                serde_json::json!({"path":"src/a.txt","content":"hello"}),
            ),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dir.join("src/a.txt")).unwrap(), "hello");
        assert_eq!(
            execute(
                &settings,
                &call("read_file", serde_json::json!({"path":"src/a.txt"}))
            )
            .unwrap(),
            "hello"
        );
        let listing = execute(
            &settings,
            &call("list_files", serde_json::json!({"path":"src"})),
        )
        .unwrap();
        assert_eq!(listing, "a.txt");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn refuses_paths_outside_the_workspace() {
        let dir = temp_dir("escape");
        let settings = settings(&dir);
        assert!(
            execute(
                &settings,
                &call("read_file", serde_json::json!({"path":"../secret"}))
            )
            .is_err()
        );
        assert!(
            execute(
                &settings,
                &call("read_file", serde_json::json!({"path":"/etc/passwd"}))
            )
            .is_err()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn runs_a_shell_command_in_the_workspace() {
        let dir = temp_dir("shell");
        let settings = settings(&dir);
        let output = execute(
            &settings,
            &call("run_shell", serde_json::json!({"command":"printf hi"})),
        )
        .unwrap();
        assert!(output.contains("hi"));
        assert!(output.contains("exit 0"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn writes_and_shell_need_approval() {
        assert!(needs_approval(&call("write_file", serde_json::json!({}))));
        assert!(needs_approval(&call("run_shell", serde_json::json!({}))));
        assert!(!needs_approval(&call("read_file", serde_json::json!({}))));
    }

    #[test]
    fn pull_requests_need_approval_and_show_their_title() {
        let call = call(
            "open_pull_request",
            serde_json::json!({"title": "Fix login", "body": "Details"}),
        );
        assert!(needs_approval(&call));
        assert_eq!(summary(&call), "open_pull_request · Fix login");
    }

    #[test]
    fn a_pr_comment_needs_approval_and_a_review_has_no_tool() {
        let comment = call(
            "pr_comment",
            serde_json::json!({"repo": "acme/app", "number": 42, "body": "Verdict: looks good, one nit in src/lib.rs:88"}),
        );
        assert!(needs_approval(&comment));
        assert_eq!(
            summary(&comment),
            "pr_comment · acme/app#42 · Verdict: looks good, one nit in src/lib.rs:88…"
        );

        // Approving and requesting changes stay the owner's: no tool at all.
        // Merging has a tool, but it runs only on the owner's card, never
        // through `needs_approval`'s plain Approve.
        let dir = temp_dir("pr-comment-merge");
        let settings = settings(&dir);
        for tool in ["pr_merge", "pr_approve", "pr_request_changes"] {
            let call = call(tool, serde_json::json!({"repo": "acme/app", "number": 42}));
            assert!(execute(&settings, &call).is_err(), "{tool} must not exist");
        }
    }

    #[test]
    fn merge_pull_request_args_are_checked_before_any_gh_call() {
        let plain = merge_args(&call(
            "merge_pull_request",
            serde_json::json!({"repo": " acme/app ", "number": 42, "head": "ABC123def456789"}),
        ))
        .unwrap();
        assert_eq!(
            plain,
            MergeArgs {
                repo: "acme/app".to_owned(),
                number: 42,
                head: "ABC123def456789".to_owned(),
                method: "squash".to_owned(),
            }
        );
        let rebase = merge_args(&call(
            "merge_pull_request",
            serde_json::json!({"repo": "acme/app", "number": 42, "head": "abc123def", "method": " Rebase"}),
        ))
        .unwrap();
        assert_eq!(rebase.method, "rebase");
        // A full SHA is accepted too: 40 is the upper bound.
        assert!(merge_args(&call(
            "merge_pull_request",
            serde_json::json!({"repo": "acme/app", "number": 42, "head": "a".repeat(40)}),
        ))
        .is_ok());

        let cases = [
            (serde_json::json!({"number": 42, "head": "abc123def"}), "merge_pull_request needs a repo as owner/name"),
            (serde_json::json!({"repo": "acme", "number": 42, "head": "abc123def"}), "not an owner/repo name: acme"),
            (serde_json::json!({"repo": "acme/app --draft", "number": 42, "head": "abc123def"}), "not an owner/repo name: acme/app --draft"),
            (serde_json::json!({"repo": "acme/app", "head": "abc123def"}), "merge_pull_request needs a PR number"),
            (serde_json::json!({"repo": "acme/app", "number": 0, "head": "abc123def"}), "merge_pull_request needs a PR number"),
            (serde_json::json!({"repo": "acme/app", "number": 42}), "merge_pull_request needs the head commit you reviewed"),
            (serde_json::json!({"repo": "acme/app", "number": 42, "head": "abc"}), "merge_pull_request head must be 4 to 40 hex characters, got \"abc\""),
            (serde_json::json!({"repo": "acme/app", "number": 42, "head": "abc123xyz"}), "merge_pull_request head must be 4 to 40 hex characters, got \"abc123xyz\""),
            (serde_json::json!({"repo": "acme/app", "number": 42, "head": "abc123def", "method": "force"}), "merge_pull_request method must be squash, merge or rebase, not \"force\""),
        ];
        for (args, expected) in cases {
            assert_eq!(
                merge_args(&call("merge_pull_request", args)).unwrap_err(),
                expected
            );
        }
        let too_long = merge_args(&call(
            "merge_pull_request",
            serde_json::json!({"repo": "acme/app", "number": 42, "head": "a".repeat(41)}),
        ))
        .unwrap_err();
        assert!(too_long.starts_with("merge_pull_request head must be 4 to 40 hex characters"));
    }

    #[test]
    fn merge_pull_request_shows_its_repo_number_and_short_head() {
        let merge = call(
            "merge_pull_request",
            serde_json::json!({"repo": "acme/app", "number": 42, "head": "abc123def456789", "method": "squash"}),
        );
        assert_eq!(summary(&merge), "merge_pull_request · acme/app#42 · abc123def");
        // The agent loop raises the merge card itself; `needs_approval`
        // never gives it a plain Approve button.
        assert!(!needs_approval(&merge));
    }

    #[test]
    fn a_pr_comment_needs_a_repo_a_number_and_a_body() {
        let dir = temp_dir("pr-comment-args");
        let settings = settings(&dir);
        let missing_repo = call("pr_comment", serde_json::json!({"number": 42, "body": "x"}));
        assert!(execute(&settings, &missing_repo).is_err());
        let bad_repo = call("pr_comment", serde_json::json!({"repo": "acme", "number": 42, "body": "x"}));
        assert!(execute(&settings, &bad_repo).is_err());
        let missing_number = call("pr_comment", serde_json::json!({"repo": "acme/app", "body": "x"}));
        assert!(execute(&settings, &missing_number).is_err());
        let empty_body = call("pr_comment", serde_json::json!({"repo": "acme/app", "number": 42, "body": "  "}));
        assert!(execute(&settings, &empty_body).is_err());
    }

    #[test]
    fn youtrack_tools_split_reads_from_writes() {
        assert!(!needs_approval(&call("youtrack_issue", serde_json::json!({"id":"WATI-1"}))));
        assert!(!needs_approval(&call("youtrack_search", serde_json::json!({"query":"x"}))));

        let comment = call(
            "youtrack_comment",
            serde_json::json!({"id": "WATI-123", "text": "Posted the PR: https://github.com/acme/app/pull/9"}),
        );
        assert!(needs_approval(&comment));
        assert_eq!(
            summary(&comment),
            "youtrack_comment · WATI-123 · Posted the PR: https://github.com/acme/app/pull/9…"
        );

        let state = call(
            "youtrack_state",
            serde_json::json!({"id": "WATI-123", "state": "2.2 Code Review"}),
        );
        assert!(needs_approval(&state));
        assert_eq!(summary(&state), "youtrack_state · WATI-123 · 2.2 Code Review");
    }

    #[test]
    fn pulls_the_first_github_pr_url_out_of_gh_output() {
        assert_eq!(
            pull_request_url("https://github.com/acme/app/pull/42\n"),
            Some("https://github.com/acme/app/pull/42".to_owned())
        );
        assert_eq!(
            pull_request_url("opened (https://github.com/acme/app/pull/7)."),
            Some("https://github.com/acme/app/pull/7".to_owned())
        );
        assert_eq!(pull_request_url("no pull request here"), None);
    }

    #[test]
    fn approval_summaries_show_write_size_and_shell_cwd() {
        let write = summary(&call(
            "write_file",
            serde_json::json!({"path":"a.txt","content":"abc"}),
        ));
        assert!(write.contains("a.txt"));
        assert!(write.contains("3 bytes"));

        let shell = summary(&call(
            "run_shell",
            serde_json::json!({"command":"ls","cwd":"src"}),
        ));
        assert!(shell.contains("ls"));
        assert!(shell.contains("cwd src"));
    }

    #[test]
    fn an_ask_user_question_parses_with_its_options_and_recommendation() {
        let call = call(
            "ask_user",
            serde_json::json!({
                "question": "  Merge acme/app#42 now?  ",
                "summary": " CI is green; Dan has not replied in two days. ",
                "options": [
                    {"id": "A", "label": "Merge now (squash)"},
                    {"id": "B", "label": "Wait for Dan's review"}
                ],
                "recommend": "a",
            }),
        );
        let question = question(&call).unwrap();
        assert_eq!(question.question, "Merge acme/app#42 now?");
        assert_eq!(question.summary, "CI is green; Dan has not replied in two days.");
        assert_eq!(
            question.options,
            vec![
                ("A".to_owned(), "Merge now (squash)".to_owned()),
                ("B".to_owned(), "Wait for Dan's review".to_owned()),
            ]
        );
        // The recommendation comes back as the option's own id, so the UI
        // can compare them directly.
        assert_eq!(question.recommendation.as_deref(), Some("A"));

        // A question is not a gated tool: it blocks on the card, not here.
        assert!(!needs_approval(&call));
        assert_eq!(summary(&call), "ask_user · Merge acme/app#42 now?");
    }

    #[test]
    fn an_ask_user_question_needs_neither_a_summary_nor_a_recommendation() {
        let question = question(&call(
            "ask_user",
            serde_json::json!({
                "question": "Lunch?",
                "options": [{"id": "yes", "label": "Yes"}, {"id": "no", "label": "No"}],
                "recommend": "",
            }),
        ))
        .unwrap();
        assert_eq!(question.summary, "");
        assert_eq!(question.options.len(), 2);
        assert_eq!(question.recommendation, None);
    }

    #[test]
    fn an_ask_user_question_without_a_question_is_rejected() {
        let options = serde_json::json!([{"id": "A", "label": "a"}, {"id": "B", "label": "b"}]);
        for args in [
            serde_json::json!({ "options": options }),
            serde_json::json!({ "question": "   ", "options": options }),
            serde_json::json!({ "question": 42, "options": options }),
        ] {
            let error = question(&call("ask_user", args)).unwrap_err();
            assert_eq!(error, "ask_user needs a question");
        }
    }

    #[test]
    fn an_ask_user_question_needs_two_to_six_options() {
        let one = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": [{"id": "A", "label": "a"}]}),
        ))
        .unwrap_err();
        assert_eq!(one, "ask_user needs at least 2 options, got 1");

        let seven: Vec<Value> = ('A'..='G')
            .map(|id| serde_json::json!({"id": id.to_string(), "label": "x"}))
            .collect();
        let seven = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": seven}),
        ))
        .unwrap_err();
        assert_eq!(seven, "ask_user takes at most 6 options, got 7");

        let none = question(&call("ask_user", serde_json::json!({"question": "Q?"}))).unwrap_err();
        assert_eq!(
            none,
            "ask_user needs an options array of 2 to 6 {id, label} objects"
        );
    }

    #[test]
    fn ask_user_option_ids_are_short_unique_and_without_whitespace() {
        let duplicate = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": [{"id": "A", "label": "a"}, {"id": "a", "label": "b"}]}),
        ))
        .unwrap_err();
        assert_eq!(duplicate, "ask_user option id \"a\" is used twice");

        let spaced = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": [{"id": "merge now", "label": "a"}, {"id": "B", "label": "b"}]}),
        ))
        .unwrap_err();
        assert_eq!(
            spaced,
            "ask_user option id \"merge now\" must not contain whitespace"
        );

        let long = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": [{"id": "ABCDEFGHIJKLM", "label": "a"}, {"id": "B", "label": "b"}]}),
        ))
        .unwrap_err();
        assert_eq!(
            long,
            "ask_user option id \"ABCDEFGHIJKLM\" is 13 characters; the limit is 12"
        );

        let missing = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": [{"label": "a"}, {"id": "B", "label": "b"}]}),
        ))
        .unwrap_err();
        assert_eq!(missing, "ask_user option 1 needs an id");
    }

    #[test]
    fn ask_user_option_labels_are_required() {
        let empty = question(&call(
            "ask_user",
            serde_json::json!({"question": "Q?", "options": [{"id": "A", "label": "a"}, {"id": "B", "label": "  "}]}),
        ))
        .unwrap_err();
        assert_eq!(empty, "ask_user option \"B\" needs a label");
    }

    #[test]
    fn an_ask_user_recommendation_must_name_an_option() {
        let call = call(
            "ask_user",
            serde_json::json!({
                "question": "Q?",
                "options": [{"id": "A", "label": "a"}, {"id": "B", "label": "b"}],
                "recommend": "C",
            }),
        );
        assert_eq!(
            question(&call).unwrap_err(),
            "ask_user recommend \"C\" is not one of the option ids: A, B"
        );
    }

    #[test]
    fn ask_user_text_lengths_are_capped() {
        let long_question = "q".repeat(301);
        assert_eq!(
            question(&call("ask_user", serde_json::json!({
                "question": long_question,
                "options": [{"id": "A", "label": "a"}, {"id": "B", "label": "b"}],
            })))
            .unwrap_err(),
            "ask_user question is 301 characters; the limit is 300"
        );

        let long_summary = "s".repeat(4_001);
        assert_eq!(
            question(&call("ask_user", serde_json::json!({
                "question": "Q?",
                "summary": long_summary,
                "options": [{"id": "A", "label": "a"}, {"id": "B", "label": "b"}],
            })))
            .unwrap_err(),
            "ask_user summary is 4001 characters; the limit is 4000"
        );

        let long_label = "l".repeat(201);
        assert_eq!(
            question(&call("ask_user", serde_json::json!({
                "question": "Q?",
                "options": [{"id": "A", "label": long_label}, {"id": "B", "label": "b"}],
            })))
            .unwrap_err(),
            "ask_user option \"A\" label is 201 characters; the limit is 200"
        );
    }
}
