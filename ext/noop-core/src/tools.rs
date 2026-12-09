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
- pr_comment {"repo": "owner/name", "number": 42, "body": "..."}: post a review comment on a pull request with the `gh` CLI. The owner must approve it. Use it for your verdict on a PR; approving, requesting changes and merging are the owner's decisions and have no tool.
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
        "youtrack_issue" => format!("youtrack_issue · {}", arg(call, "id").unwrap_or("?")),
        "youtrack_search" => format!("youtrack_search · {}", arg(call, "query").unwrap_or("?")),
        "read_file" => format!("read_file · {}", arg(call, "path").unwrap_or("?")),
        "list_files" => format!("list_files · {}", arg(call, "path").unwrap_or(".")),
        other => other.to_owned(),
    }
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

/// Posts a review comment on a pull request. This is the agent's only PR write:
/// approving, requesting changes and merging stay the owner's decisions, so
/// there is no tool for them.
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

fn run_shell(root: &Path, call: &ToolCall) -> Result<String, String> {    let command = arg(call, "command")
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
    #[test]
    fn a_pr_comment_needs_approval_and_has_no_merge_tool() {
        let comment = call(
            "pr_comment",
            serde_json::json!({"repo": "acme/app", "number": 42, "body": "Verdict: looks good, one nit in src/lib.rs:88"}),
        );
        assert!(needs_approval(&comment));
        assert_eq!(
            summary(&comment),
            "pr_comment · acme/app#42 · Verdict: looks good, one nit in src/lib.rs:88…"
        );

        // The three PR decisions that must stay the owner's have no tool at all.
        let dir = temp_dir("pr-comment-merge");
        let settings = settings(&dir);
        for tool in ["pr_merge", "pr_approve", "pr_request_changes"] {
            let call = call(tool, serde_json::json!({"repo": "acme/app", "number": 42}));
            assert!(execute(&settings, &call).is_err(), "{tool} must not exist");
        }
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

    fn youtrack_tools_split_reads_from_writes() {        assert!(!needs_approval(&call("youtrack_issue", serde_json::json!({"id":"WATI-1"}))));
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
}
