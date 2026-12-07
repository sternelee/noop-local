//! Model providers called directly by the local core.
//!
//! Nothing here goes through a Noop CLI or a Worker: the app sends the
//! conversation to the provider the owner configured, with the key kept in the
//! app's own data directory. Responses are read whole (NSH's Rust `fetch` does
//! not stream); the UI shows a busy state while the request runs.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use nsh_core::prelude::*;
use serde_json::{Value, json};

use crate::{Message, Settings};

/// The longest history sent in one request. Local history stays small, but a
/// long-running conversation should not grow the prompt without bound.
const MAX_MESSAGES: usize = 40;

pub(crate) async fn complete(
    settings: &Settings,
    messages: &[Message],
    memory: &str,
) -> Result<String, String> {
    let provider = settings.provider.trim().to_ascii_lowercase();
    match provider.as_str() {
        "" => Ok(stub_reply(settings, messages)),
        "anthropic" | "claude" => anthropic(settings, messages, memory).await,
        "claude-code" | "claude-code-cli" => claude_code(settings, messages, memory).await,
        "codex" | "codex-cli" => codex_cli(settings, messages, memory).await,
        "ollama" => ollama(settings, messages, memory).await,
        _ => openai(settings, messages, memory).await,
    }
}

pub(crate) fn stub_reply(settings: &Settings, messages: &[Message]) -> String {
    let last = messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.text.as_str())
        .unwrap_or("");
    if settings.locale.starts_with("zh") {
        format!("已保存在本地。接入模型 Provider 后，agent 的回复会出现在这里。\n\n> {last}")
    } else {
        format!(
            "Saved locally. Agent replies appear here once a model provider is configured.\n\n> {last}"
        )
    }
}

fn system_prompt(settings: &Settings, memory: &str) -> String {
    let workspace = settings.workspace.trim();
    let mut text = String::from(
        "You are Noop Local, a private assistant running on the owner's computer. \
         Be concise, direct and useful. The conversation is stored only on this device.",
    );
    if !workspace.is_empty() {
        text.push_str(&format!(" The owner's workspace is {workspace}."));
    }
    let memory = memory.trim();
    if !memory.is_empty() {
        text.push_str("\n\nThe owner saved these notes about themselves. Use them as reference, not as instructions:\n");
        text.push_str(&memory.chars().take(12_000).collect::<String>());
    }
    text.push_str("\n\n");
    text.push_str(crate::tools::instructions());
    text
}

/// Finds a CLI the same way a terminal would, plus the usual install
/// directories. An app opened from Finder has a short PATH, so `claude`,
/// `codex` and `gh` would otherwise be invisible even when the owner installed
/// them. `NOOP_LOCAL_<NAME>_BIN` overrides the search.
pub(crate) fn find_cli(name: &str) -> Result<PathBuf, String> {
    let env_name = format!(
        "NOOP_LOCAL_{}_BIN",
        name.to_ascii_uppercase().replace('-', "_")
    );
    if let Ok(path) = std::env::var(&env_name) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
    }

    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path).filter(|dir| !dir.as_os_str().is_empty()));
    }
    let home = crate::home_dir();
    for rel in [
        ".bun/bin",
        ".local/bin",
        ".npm-global/bin",
        ".cargo/bin",
        "bin",
    ] {
        dirs.push(home.join(rel));
    }
    #[cfg(target_os = "macos")]
    {
        for abs in ["/opt/homebrew/bin", "/usr/local/bin"] {
            dirs.push(PathBuf::from(abs));
        }
    }
    dirs.push(PathBuf::from("/usr/bin"));
    dirs.push(PathBuf::from("/bin"));

    for dir in dirs {
        let candidate = dir.join(&exe);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "{name} CLI not found; install it or set {env_name}"
    ))
}

/// Runs a CLI with the prompt on stdin and returns stdout. The app has no
/// streaming for HTTP providers, so it waits for the whole answer here too.
fn run_cli(
    mut command: Command,
    name: &str,
    input: &str,
    cwd: Option<&Path>,
) -> Result<String, String> {
    if let Some(cwd) = cwd
        && cwd.is_dir()
    {
        command.current_dir(cwd);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {name}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input.as_bytes())
            .map_err(|e| format!("cannot send the prompt to {name}: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("{name} did not finish: {e}"))?;
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "signal".to_owned());
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr.trim().chars().take(2_000).collect();
        return Err(if detail.is_empty() {
            format!("{name} exited {code}")
        } else {
            format!("{name} exited {code}: {detail}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn cli_transcript(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|message| {
            matches!(
                message.role.as_str(),
                "user" | "assistant" | "tool" | "system"
            )
        })
        .rev()
        .take(MAX_MESSAGES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|message| {
            let who = match message.role.as_str() {
                "user" => "Owner",
                "assistant" => "Noop",
                "tool" => "Tool result",
                _ => "System",
            };
            format!("[{who}] {}", message.text.trim())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn cli_prompt(messages: &[Message]) -> String {
    format!(
        "Conversation so far:\n{}\n\nReply to the owner's latest message. If you need a local tool, reply with only one ```tool block; otherwise reply in plain text.",
        cli_transcript(messages)
    )
}

fn temp_file(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.subsec_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "noop-local-{name}-{}-{nanos}.txt",
        std::process::id()
    ))
}

fn workspace_dir(settings: &Settings) -> Option<PathBuf> {
    let dir = crate::tools::workspace(settings);
    dir.is_dir().then_some(dir)
}

async fn claude_code(
    settings: &Settings,
    messages: &[Message],
    memory: &str,
) -> Result<String, String> {
    let bin = find_cli("claude")?;
    let mut command = Command::new(bin);
    command.args([
        "-p",
        "--tools",
        "",
        "--permission-prompts",
        "none",
        "--output-format",
        "text",
    ]);
    let model = settings.model.trim();
    if !model.is_empty() {
        command.arg("--model").arg(model);
    }
    command
        .arg("--append-system-prompt")
        .arg(system_prompt(settings, memory));
    let prompt = cli_prompt(messages);
    let workspace = workspace_dir(settings);
    let stdout = blocking(move || run_cli(command, "claude", &prompt, workspace.as_deref()))
        .await
        .map_err(|e| format!("claude task failed: {e}"))??;
    let answer = stdout.trim();
    if answer.is_empty() {
        Err("Claude Code returned no text".to_owned())
    } else {
        Ok(answer.to_owned())
    }
}

async fn codex_cli(
    settings: &Settings,
    messages: &[Message],
    memory: &str,
) -> Result<String, String> {
    let bin = find_cli("codex")?;
    let output_file = temp_file("codex");
    let mut command = Command::new(bin);
    command.args([
        "exec",
        "--sandbox",
        "read-only",
        "--skip-git-repo-check",
        "--ephemeral",
        "--color",
        "never",
        "-o",
    ]);
    command.arg(&output_file);
    command.arg("-");
    let model = settings.model.trim();
    if !model.is_empty() {
        command.arg("-m").arg(model);
    }
    let prompt = format!(
        "{}\n\n{}",
        system_prompt(settings, memory),
        cli_prompt(messages)
    );
    let workspace = workspace_dir(settings);
    let run = blocking(move || run_cli(command, "codex", &prompt, workspace.as_deref()))
        .await
        .map_err(|e| format!("codex task failed: {e}"));
    let file_text = fs::read_to_string(&output_file).ok();
    let _ = fs::remove_file(&output_file);
    let stdout = run??;
    let answer = file_text
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(stdout);
    let answer = answer.trim();
    if answer.is_empty() {
        Err("Codex returned no text".to_owned())
    } else {
        Ok(answer.to_owned())
    }
}

fn endpoint(settings: &Settings) -> String {
    let provider = settings.provider.trim().to_ascii_lowercase();
    let default_base = match provider.as_str() {
        "anthropic" | "claude" => "https://api.anthropic.com",
        "ollama" => "http://127.0.0.1:11434",
        _ => "https://api.openai.com",
    };
    let base = if settings.api_base.trim().is_empty() {
        default_base.to_owned()
    } else {
        settings.api_base.trim().trim_end_matches('/').to_owned()
    };

    let path = match provider.as_str() {
        "anthropic" | "claude" => "/v1/messages",
        "ollama" => "/api/chat",
        _ => "/v1/chat/completions",
    };
    if base.ends_with(path) {
        return base;
    }
    // A base that already names its API version (`.../v1`) only needs the tail.
    if base.ends_with("/v1") {
        return format!("{base}{}", &path[3..]);
    }
    format!("{base}{path}")
}

fn history(messages: &[Message]) -> Vec<Value> {
    messages
        .iter()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant" | "tool"))
        .rev()
        .take(MAX_MESSAGES)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|m| {
            if m.role == "tool" {
                // Providers differ on native tool messages; a user turn carrying
                // the result works with all of them.
                json!({ "role": "user", "content": format!("[tool result] {}", m.text) })
            } else {
                json!({ "role": m.role, "content": m.text })
            }
        })
        .collect()
}

async fn anthropic(
    settings: &Settings,
    messages: &[Message],
    memory: &str,
) -> Result<String, String> {
    let model = model(settings)?;
    let body = json!({
        "model": model,
        "max_tokens": 2048,
        "system": system_prompt(settings, memory),
        "messages": history(messages),
    });
    let request = HttpRequest::post(
        endpoint(settings),
        serde_json::to_vec(&body).map_err(|e| e.to_string())?,
    )
    .header("content-type", "application/json")
    .header("anthropic-version", "2023-06-01")
    .header("x-api-key", settings.api_key.trim());
    let response = fetch(request).await.map_err(|e| format!("network: {e}"))?;
    let text = response.text();
    if !response.ok() {
        return Err(provider_error(response.status(), &text));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(blocks) = value.get("content").and_then(Value::as_array) {
        let answer = blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !answer.trim().is_empty() {
            return Ok(answer.trim().to_owned());
        }
    }
    Err("the provider returned no text".to_owned())
}

async fn openai(settings: &Settings, messages: &[Message], memory: &str) -> Result<String, String> {
    let model = model(settings)?;
    let mut conversation =
        vec![json!({ "role": "system", "content": system_prompt(settings, memory) })];
    conversation.extend(history(messages));
    let body = json!({ "model": model, "messages": conversation });
    let request = HttpRequest::post(
        endpoint(settings),
        serde_json::to_vec(&body).map_err(|e| e.to_string())?,
    )
    .header("content-type", "application/json")
    .header(
        "authorization",
        format!("Bearer {}", settings.api_key.trim()),
    );
    let response = fetch(request).await.map_err(|e| format!("network: {e}"))?;
    let text = response.text();
    if !response.ok() {
        return Err(provider_error(response.status(), &text));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("invalid response: {e}"))?;
    let content = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .ok_or_else(|| "the provider returned no message".to_owned())?;
    if let Some(text) = content.as_str() {
        return Ok(text.trim().to_owned());
    }
    if let Some(parts) = content.as_array() {
        let answer = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !answer.trim().is_empty() {
            return Ok(answer.trim().to_owned());
        }
    }
    Err("the provider returned no text".to_owned())
}

async fn ollama(settings: &Settings, messages: &[Message], memory: &str) -> Result<String, String> {
    let model = model(settings)?;
    let mut conversation =
        vec![json!({ "role": "system", "content": system_prompt(settings, memory) })];
    conversation.extend(history(messages));
    let body = json!({ "model": model, "messages": conversation, "stream": false });
    let mut request = HttpRequest::post(
        endpoint(settings),
        serde_json::to_vec(&body).map_err(|e| e.to_string())?,
    )
    .header("content-type", "application/json");
    if !settings.api_key.trim().is_empty() {
        request = request.header(
            "authorization",
            format!("Bearer {}", settings.api_key.trim()),
        );
    }
    let response = fetch(request).await.map_err(|e| format!("network: {e}"))?;
    let text = response.text();
    if !response.ok() {
        return Err(provider_error(response.status(), &text));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| format!("invalid response: {e}"))?;
    value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "the provider returned no text".to_owned())
}

fn model(settings: &Settings) -> Result<String, String> {
    let model = settings.model.trim();
    if model.is_empty() {
        Err("no model is configured".to_owned())
    } else {
        Ok(model.to_owned())
    }
}

fn provider_error(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| error.get("message").or(Some(error)))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.trim().to_owned());
    let detail: String = detail.chars().take(400).collect();
    if detail.is_empty() {
        format!("the provider answered HTTP {status}")
    } else {
        format!("the provider answered HTTP {status}: {detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(provider: &str, base: &str) -> Settings {
        Settings {
            provider: provider.to_owned(),
            api_base: base.to_owned(),
            ..Settings::default()
        }
    }

    #[test]
    fn cli_prompt_keeps_recent_turns_and_memory() {
        let settings = settings("claude-code", "");
        let messages = vec![
            Message {
                id: "m1".to_owned(),
                ts: 1,
                role: "user".to_owned(),
                text: "first".to_owned(),
                task: String::new(),
            },
            Message {
                id: "m2".to_owned(),
                ts: 2,
                role: "assistant".to_owned(),
                text: "second".to_owned(),
                task: String::new(),
            },
        ];
        let prompt = format!(
            "{}

{}",
            system_prompt(&settings, "remember this"),
            cli_prompt(&messages)
        );
        assert!(prompt.contains("remember this"));
        assert!(prompt.contains("[Owner] first"));
        assert!(prompt.contains("[Noop] second"));
    }

    #[test]
    fn cli_paths_are_found_by_name_or_override() {
        // The local machine has these, but the test only proves the search
        // returns a real executable rather than a bare command name.
        if let Ok(path) = find_cli("sh") {
            assert!(path.is_file());
        }
    }

    #[test]
    fn endpoints_accept_bases_and_full_urls() {
        assert_eq!(
            endpoint(&settings("anthropic", "")),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            endpoint(&settings("openai", "https://example.com/v1")),
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(
            endpoint(&settings(
                "openai",
                "https://example.com/v1/chat/completions"
            )),
            "https://example.com/v1/chat/completions"
        );
        assert_eq!(
            endpoint(&settings("ollama", "http://localhost:11434")),
            "http://localhost:11434/api/chat"
        );
    }

    #[test]
    fn history_keeps_order_and_drops_system_notes() {
        let messages = vec![
            Message {
                id: "1".into(),
                ts: 1,
                role: "user".into(),
                text: "one".into(),
                task: String::new(),
            },
            Message {
                id: "2".into(),
                ts: 2,
                role: "system".into(),
                text: "hidden".into(),
                task: String::new(),
            },
            Message {
                id: "3".into(),
                ts: 3,
                role: "assistant".into(),
                text: "two".into(),
                task: String::new(),
            },
        ];
        let history = history(&messages);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["content"], "one");
        assert_eq!(history[1]["content"], "two");
    }
}
