//! Noop Local's Rust core: one in-process module that owns the app's data.
//!
//! There is no daemon, no Worker and no HTTP server here. TSX calls
//! [`Local::request`] with a route and a JSON body, and the core reads and
//! writes plain files under the platform's application-support directory.
//! Keeping the boundary at one JSON request makes every operation testable
//! from `cargo test` and keeps the TSX layer free of filesystem code.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod providers;
mod tools;

/// The module TSX imports from `noop-core`.
#[native_module("noop-core")]
fn native(registry: &mut Registry) {
    registry.module::<Local>();
}

/// Local state, exposed to TSX as `Local`.
#[module]
pub struct Local;

#[module]
impl Local {
    /// Runs one local request: `route` names the operation, `body` is its JSON
    /// input. Resolves with the JSON result; rejects with a plain message.
    ///
    /// Routes: `/startup`, `/state`, `/message`, `/approve`, `/retry`,
    /// `/memory`, `/routine`, `/routine/delete`, `/settings`, `/clear`,
    /// `/health`.
    pub async fn request(route: String, body: String) -> Result<String, String> {
        if route == "/startup" {
            return startup_flow().await;
        }
        if route == "/message" {
            return message_flow(body).await;
        }
        if route == "/approve" {
            return approve_flow(body).await;
        }
        if route == "/retry" {
            return retry_flow(body).await;
        }
        blocking(move || {
            let _guard = lock();
            dispatch(&route, &body)
        })
        .await
        .map_err(|e| format!("local task failed: {e}"))?
    }
}

fn lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn dispatch(route: &str, body: &str) -> Result<String, String> {
    match route {
        "/health" => Ok(json!({ "ok": true, "dataDir": data_dir() }).to_string()),
        "/state" => state_json(),
        "/message" => send_message(body),
        "/memory" => save_memory(body),
        "/routine" => save_routine(body),
        "/routine/delete" => delete_routine(body),
        "/settings" => save_settings(body),
        "/clear" => clear_messages(),
        other => Err(format!("unknown route: {other}")),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    display_name: String,
    workspace: String,
    provider: String,
    model: String,
    api_base: String,
    /// Kept only in this app's data directory (0600 on Unix). It never leaves
    /// the machine except in the request to the provider the owner chose.
    api_key: String,
    locale: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            display_name: "You".to_owned(),
            workspace: home_dir().join("NoopLocal").display().to_string(),
            provider: String::new(),
            model: String::new(),
            api_base: String::new(),
            api_key: String::new(),
            locale: "zh".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Message {
    id: String,
    ts: u64,
    role: String,
    text: String,
    /// The task this message belongs to. Older stores have none.
    #[serde(default)]
    pub(crate) task: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Task {
    pub id: String,
    pub title: String,
    pub status: String,
    pub created: u64,
    pub updated: u64,
    /// The pull request opened for this task, when the agent used
    /// `open_pull_request`. Older stores have no field.
    #[serde(default)]
    pub pr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub id: String,
    pub task: String,
    pub tool: String,
    pub args: Value,
    pub summary: String,
    pub created: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Routine {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub updated: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn message_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("m-{}-{}", now_ms(), SEQ.fetch_add(1, Ordering::Relaxed))
}

fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            return PathBuf::from(profile);
        }
    }
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

/// Where this app keeps its data. `NOOP_LOCAL_HOME` overrides it, which the
/// tests and a portable install use.
fn data_dir() -> PathBuf {
    if let Ok(home) = std::env::var("NOOP_LOCAL_HOME") {
        return PathBuf::from(home);
    }
    #[cfg(target_os = "macos")]
    {
        return home_dir().join("Library/Application Support/NoopLocal");
    }
    #[cfg(target_os = "ios")]
    {
        return home_dir().join("Library/Application Support/NoopLocal");
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("NoopLocal");
        }
        return home_dir().join("NoopLocal");
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("noop-local");
        }
        return home_dir().join(".local/share/noop-local");
    }
    #[allow(unreachable_code)]
    home_dir().join(".noop-local")
}

fn ensure_root(root: &Path) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(root, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn ensure_dir() -> Result<PathBuf, String> {
    let dir = data_dir();
    ensure_root(&dir)?;
    Ok(dir)
}

fn settings_path(root: &Path) -> PathBuf {
    root.join("settings.json")
}

fn messages_path(root: &Path) -> PathBuf {
    root.join("messages.jsonl")
}

fn tasks_path(root: &Path) -> PathBuf {
    root.join("tasks.json")
}

fn pending_path(root: &Path) -> PathBuf {
    root.join("pending.json")
}

fn memory_path(root: &Path) -> PathBuf {
    root.join("memory.md")
}

fn routines_path(root: &Path) -> PathBuf {
    root.join("routines.json")
}

fn load_memory(root: &Path) -> String {
    fs::read_to_string(memory_path(root)).unwrap_or_default()
}

fn load_routines(root: &Path) -> Vec<Routine> {
    fs::read_to_string(routines_path(root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_routines(root: &Path, routines: &[Routine]) -> Result<(), String> {
    write_atomic(
        &routines_path(root),
        &serde_json::to_string_pretty(routines).map_err(|e| e.to_string())?,
    )
}

fn load_tasks(root: &Path) -> Vec<Task> {
    fs::read_to_string(tasks_path(root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_tasks(root: &Path, tasks: &[Task]) -> Result<(), String> {
    write_atomic(
        &tasks_path(root),
        &serde_json::to_string_pretty(tasks).map_err(|e| e.to_string())?,
    )
}

fn load_pending(root: &Path) -> Option<Pending> {
    fs::read_to_string(pending_path(root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

fn save_pending(root: &Path, pending: Option<&Pending>) -> Result<(), String> {
    let path = pending_path(root);
    match pending {
        Some(pending) => write_atomic(
            &path,
            &serde_json::to_string_pretty(pending).map_err(|e| e.to_string())?,
        ),
        None => {
            if path.exists() {
                fs::remove_file(&path).map_err(|e| format!("cannot clear approval: {e}"))?;
            }
            Ok(())
        }
    }
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_root(parent)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    if cfg!(windows) && path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| format!("cannot replace {}: {e}", path.display()))
}

fn create_task(root: &Path, title: String) -> Task {
    let tasks = load_tasks(root);
    let next = tasks
        .iter()
        .filter_map(|task| task.id.strip_prefix("T-")?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let task = Task {
        id: format!("T-{next:04}"),
        title,
        status: "active".to_owned(),
        created: now_ms(),
        updated: now_ms(),
        pr: String::new(),
    };
    let mut all = tasks;
    all.push(task.clone());
    let _ = save_tasks(root, &all);
    task
}

fn set_task_pr(root: &Path, id: &str, url: &str) -> Result<(), String> {
    let mut tasks = load_tasks(root);
    if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
        task.pr = url.to_owned();
        task.updated = now_ms();
        save_tasks(root, &tasks)?;
    }
    Ok(())
}

/// Records a PR opened by the agent against the task that asked for it.
fn record_task_pr(
    root: &Path,
    task: &str,
    call: &tools::ToolCall,
    result: &str,
) -> Result<(), String> {
    if call.tool != "open_pull_request" {
        return Ok(());
    }
    if let Some(url) = tools::pull_request_url(result) {
        set_task_pr(root, task, &url)?;
    }
    Ok(())
}

fn set_task_status(root: &Path, id: &str, status: &str) -> Result<(), String> {
    let mut tasks = load_tasks(root);
    if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
        task.status = status.to_owned();
        task.updated = now_ms();
        save_tasks(root, &tasks)?;
    }
    Ok(())
}

fn append_note(root: &Path, task: &str, role: &str, text: &str) -> Result<(), String> {
    append_message(
        root,
        &Message {
            id: message_id(),
            ts: now_ms(),
            role: role.to_owned(),
            text: text.to_owned(),
            task: task.to_owned(),
        },
    )
}

fn title_of(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let title: String = line.chars().take(80).collect();
    if title.is_empty() {
        "Untitled".to_owned()
    } else {
        title
    }
}

fn load_settings(root: &Path) -> Settings {
    match fs::read_to_string(settings_path(root)) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Settings::default(),
    }
}

fn save_settings_file(root: &Path, settings: &Settings) -> Result<(), String> {
    ensure_root(root)?;
    let path = settings_path(root);
    let tmp = root.join("settings.json.tmp");
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("cannot write settings: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot restrict settings: {e}"))?;
    }
    if cfg!(windows) && path.exists() {
        let _ = fs::remove_file(&path);
    }
    fs::rename(&tmp, &path).map_err(|e| format!("cannot replace settings: {e}"))
}

fn load_messages(root: &Path) -> Vec<Message> {
    let path = messages_path(root);
    let Ok(file) = fs::File::open(&path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Message>(&line).ok())
        .collect()
}

fn append_message(root: &Path, message: &Message) -> Result<(), String> {
    ensure_root(root)?;
    let path = messages_path(root);
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let line = serde_json::to_string(message).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| format!("cannot append message: {e}"))?;
    file.flush()
        .map_err(|e| format!("cannot flush messages: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn state_value(root: &Path, settings: &Settings, messages: &[Message]) -> Value {
    json!({
        "settings": settings,
        "messages": messages,
        "tasks": load_tasks(root),
        "pending": load_pending(root),
        "memory": load_memory(root),
        "routines": load_routines(root),
        "dataDir": root,
        "version": env!("CARGO_PKG_VERSION"),
    })
}

fn state_json_at(root: &Path) -> Result<String, String> {
    let settings = load_settings(root);
    let messages = load_messages(root);
    Ok(state_value(root, &settings, &messages).to_string())
}

fn state_json() -> Result<String, String> {
    let root = ensure_dir()?;
    state_json_at(&root)
}

/// The first request of a fresh app process. Tasks left `active` (or waiting
/// without a pending approval) are marked failed with a note, so they do not
/// stay stuck forever. A waiting task whose approval is still on disk stays
/// waiting. This is deliberately separate from `/state`: reading state must
/// never rewrite tasks while an agent is running.
async fn startup_flow() -> Result<String, String> {
    blocking(startup)
        .await
        .map_err(|e| format!("local task failed: {e}"))?
}

fn startup() -> Result<String, String> {
    let root = ensure_dir()?;
    startup_at(&root)
}

fn startup_at(root: &Path) -> Result<String, String> {
    ensure_root(root)?;
    let _guard = lock();
    recover_interrupted_tasks(root)?;
    state_json_at(root)
}

fn recover_interrupted_tasks(root: &Path) -> Result<(), String> {
    let mut tasks = load_tasks(root);
    if tasks.is_empty() {
        return Ok(());
    }
    let pending = load_pending(root);
    let settings = load_settings(root);
    let mut changed = false;
    let mut interrupted = Vec::new();
    for task in &mut tasks {
        let has_approval = pending
            .as_ref()
            .is_some_and(|pending| pending.task == task.id);
        if has_approval && (task.status == "active" || task.status == "waiting") {
            // The process stopped between saving the approval and setting the
            // status: keep the approval usable.
            if task.status != "waiting" {
                task.status = "waiting".to_owned();
                task.updated = now_ms();
                changed = true;
            }
            continue;
        }
        if task.status == "active" || task.status == "waiting" {
            task.status = "failed".to_owned();
            task.updated = now_ms();
            changed = true;
            interrupted.push(task.id.clone());
        }
    }
    if !changed {
        return Ok(());
    }
    save_tasks(root, &tasks)?;
    let note = if settings.locale.starts_with("zh") {
        "应用在这次任务完成前停止了；可以重试。"
    } else {
        "The app stopped before this task finished; you can retry it."
    };
    for id in interrupted {
        append_note(root, &id, "system", note)?;
    }
    Ok(())
}

fn pending_waiting_error() -> String {
    "an action is waiting for approval; approve or deny it first".to_owned()
}

async fn message_flow(body: String) -> Result<String, String> {
    let input: Value = serde_json::from_str(&body).map_err(|e| format!("invalid request: {e}"))?;
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "message text is empty".to_owned())?;
    if text.chars().count() > 20_000 {
        return Err("message is longer than 20000 characters".to_owned());
    }

    let root = ensure_dir()?;
    let (settings, task) = {
        let _guard = lock();
        if load_pending(&root).is_some() {
            return Err(pending_waiting_error());
        }
        let task = create_task(&root, title_of(text));
        let user = Message {
            id: message_id(),
            ts: now_ms(),
            role: "user".to_owned(),
            text: text.to_owned(),
            task: task.id.clone(),
        };
        append_message(&root, &user)?;
        (load_settings(&root), task)
    };

    if settings.provider.trim().is_empty() {
        let reply = providers::stub_reply(&settings, &load_messages(&root));
        let _guard = lock();
        append_note(&root, &task.id, "system", &reply)?;
        set_task_status(&root, &task.id, "done")?;
        return state_json_at(&root);
    }

    if let Err(error) = run_agent(&root, &settings, &task.id).await {
        let _guard = lock();
        let note = if settings.locale.starts_with("zh") {
            format!("agent 停止：{error}")
        } else {
            format!("The agent stopped: {error}")
        };
        append_note(&root, &task.id, "system", &note)?;
        set_task_status(&root, &task.id, "failed")?;
    }
    state_json_at(&root)
}

/// Runs the model until it answers without a tool call, or stops at an action
/// that needs the owner's approval.
async fn run_agent(root: &Path, settings: &Settings, task: &str) -> Result<(), String> {
    const MAX_STEPS: usize = 8;
    for _ in 0..MAX_STEPS {
        let messages = {
            let _guard = lock();
            load_messages(root)
        };
        let memory = {
            let _guard = lock();
            load_memory(root)
        };
        let reply = providers::complete(settings, &messages, &memory).await?;
        let (text, call) = tools::parse(&reply);
        {
            let _guard = lock();
            let shown = if text.is_empty() {
                if settings.locale.starts_with("zh") {
                    "正在使用工具…"
                } else {
                    "Using a tool…"
                }
                .to_owned()
            } else {
                text
            };
            if let Some(url) = tools::pull_request_url(&shown) {
                set_task_pr(root, task, &url)?;
            }
            append_note(root, task, "assistant", &shown)?;
        }

        let Some(call) = call else {
            let _guard = lock();
            set_task_status(root, task, "done")?;
            return Ok(());
        };

        if tools::needs_approval(&call) {
            let pending = Pending {
                id: format!("P-{}", &message_id()[2..]),
                task: task.to_owned(),
                tool: call.tool.clone(),
                args: call.args.clone(),
                summary: tools::summary(&call),
                created: now_ms(),
            };
            let _guard = lock();
            if load_pending(root).is_some() {
                return Err(pending_waiting_error());
            }
            save_pending(root, Some(&pending))?;
            set_task_status(root, task, "waiting")?;
            let note = if settings.locale.starts_with("zh") {
                format!("需要你的批准：{}", pending.summary)
            } else {
                format!("Needs your approval: {}", pending.summary)
            };
            append_note(root, task, "system", &note)?;
            return Ok(());
        }

        let call_for_run = call.clone();
        let settings_for_run = settings.clone();
        let result = match blocking(move || tools::execute(&settings_for_run, &call_for_run)).await
        {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => format!("tool error: {error}"),
            Err(error) => format!("tool task failed: {error}"),
        };
        let _guard = lock();
        record_task_pr(root, task, &call, &result)?;
        append_note(
            root,
            task,
            "tool",
            &format!("{} → {result}", tools::summary(&call)),
        )?;
    }

    let _guard = lock();
    let note = if settings.locale.starts_with("zh") {
        "已达到 8 次工具调用上限，先停在这里。"
    } else {
        "Stopped after 8 tool calls."
    };
    append_note(root, task, "system", note)?;
    set_task_status(root, task, "failed")
}

/// Approves or denies the pending action and lets the model continue.
async fn approve_flow(body: String) -> Result<String, String> {
    let input: Value = serde_json::from_str(&body).map_err(|e| format!("invalid approval: {e}"))?;
    let id = input.get("id").and_then(Value::as_str).unwrap_or("");
    let approve = input
        .get("approve")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let root = ensure_dir()?;
    let (pending, settings) = {
        let _guard = lock();
        let pending =
            load_pending(&root).ok_or_else(|| "no action is waiting for approval".to_owned())?;
        if !id.is_empty() && pending.id != id {
            return Err("that action is no longer waiting".to_owned());
        }
        save_pending(&root, None)?;
        (pending, load_settings(&root))
    };

    let call = tools::ToolCall {
        tool: pending.tool.clone(),
        args: pending.args.clone(),
    };
    let result = if approve {
        let settings_for_run = settings.clone();
        let call_for_run = call.clone();
        match blocking(move || tools::execute(&settings_for_run, &call_for_run)).await {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => format!("tool error: {error}"),
            Err(error) => format!("tool task failed: {error}"),
        }
    } else {
        if settings.locale.starts_with("zh") {
            "你拒绝了这次操作。"
        } else {
            "The owner denied this action."
        }
        .to_owned()
    };
    {
        let _guard = lock();
        record_task_pr(&root, &pending.task, &call, &result)?;
        append_note(
            &root,
            &pending.task,
            "tool",
            &format!("{} → {result}", pending.summary),
        )?;
        set_task_status(&root, &pending.task, "active")?;
    }
    if let Err(error) = run_agent(&root, &settings, &pending.task).await {
        let _guard = lock();
        let note = if settings.locale.starts_with("zh") {
            format!("agent 停止：{error}")
        } else {
            format!("The agent stopped: {error}")
        };
        append_note(&root, &pending.task, "system", &note)?;
        set_task_status(&root, &pending.task, "failed")?;
    }
    state_json_at(&root)
}

fn save_memory_at(root: &Path, body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid memory: {e}"))?;
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if text.chars().count() > 12_000 {
        return Err("memory is longer than 12000 characters".to_owned());
    }
    write_atomic(&memory_path(root), text)?;
    state_json_at(root)
}

fn save_memory(body: &str) -> Result<String, String> {
    let root = ensure_dir()?;
    save_memory_at(&root, body)
}

fn save_routine_at(root: &Path, body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid routine: {e}"))?;
    let id = input.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let prompt = input
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if prompt.is_empty() {
        return Err("routine prompt is empty".to_owned());
    }
    if prompt.chars().count() > 20_000 {
        return Err("routine is longer than 20000 characters".to_owned());
    }
    let name = input
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let name: String = if name.is_empty() {
        title_of(prompt)
    } else {
        name.chars().take(80).collect()
    };
    let mut routines = load_routines(root);
    let now = now_ms();
    if let Some(routine) = routines.iter_mut().find(|routine| routine.id == id) {
        routine.name = name;
        routine.prompt = prompt.to_owned();
        routine.updated = now;
    } else {
        let next = routines
            .iter()
            .filter_map(|routine| routine.id.strip_prefix("R-")?.parse::<u32>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        routines.push(Routine {
            id: format!("R-{next:04}"),
            name,
            prompt: prompt.to_owned(),
            updated: now,
        });
    }
    save_routines(root, &routines)?;
    state_json_at(root)
}

fn save_routine(body: &str) -> Result<String, String> {
    let root = ensure_dir()?;
    save_routine_at(&root, body)
}

fn delete_routine_at(root: &Path, body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid routine: {e}"))?;
    let id = input.get("id").and_then(Value::as_str).unwrap_or("");
    let routines: Vec<Routine> = load_routines(root)
        .into_iter()
        .filter(|routine| routine.id != id)
        .collect();
    save_routines(root, &routines)?;
    state_json_at(root)
}

fn delete_routine(body: &str) -> Result<String, String> {
    let root = ensure_dir()?;
    delete_routine_at(&root, body)
}

/// Sends the last user message of a failed task again as a new task.
async fn retry_flow(body: String) -> Result<String, String> {
    let input: Value = serde_json::from_str(&body).map_err(|e| format!("invalid retry: {e}"))?;
    let id = input.get("task").and_then(Value::as_str).unwrap_or("");
    let root = ensure_dir()?;
    let text = {
        let _guard = lock();
        if load_pending(&root).is_some() {
            return Err(pending_waiting_error());
        }
        let task = load_tasks(&root)
            .into_iter()
            .find(|task| task.id == id)
            .ok_or_else(|| "that task does not exist".to_owned())?;
        if task.status != "failed" {
            return Err("only a failed task can be retried".to_owned());
        }
        load_messages(&root)
            .into_iter()
            .rev()
            .find(|message| message.role == "user" && message.task == id)
            .map(|message| message.text)
            .ok_or_else(|| "that task has no message to retry".to_owned())?
    };
    message_flow(json!({ "text": text }).to_string()).await
}

fn send_message_at(root: &Path, body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid request: {e}"))?;
    let text = input
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "message text is empty".to_owned())?;
    if text.chars().count() > 20_000 {
        return Err("message is longer than 20000 characters".to_owned());
    }

    let settings = load_settings(root);
    let user = Message {
        id: message_id(),
        ts: now_ms(),
        role: "user".to_owned(),
        text: text.to_owned(),
        task: String::new(),
    };
    append_message(root, &user)?;

    let reply = if settings.locale.starts_with("zh") {
        "已保存在本地。接入模型 Provider 后，agent 的回复会出现在这里。"
    } else {
        "Saved locally. Agent replies appear here once a model provider is configured."
    };
    let assistant = Message {
        id: message_id(),
        ts: now_ms(),
        role: "assistant".to_owned(),
        text: format!("{reply}\n\n> {text}"),
        task: String::new(),
    };
    append_message(root, &assistant)?;

    let messages = load_messages(root);
    Ok(state_value(root, &settings, &messages).to_string())
}

fn send_message(body: &str) -> Result<String, String> {
    let root = ensure_dir()?;
    send_message_at(&root, body)
}

fn save_settings_at(root: &Path, body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid settings: {e}"))?;
    let mut settings = load_settings(root);
    let read = |key: &str, current: &mut String| {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            *current = value.trim().to_owned();
        }
    };
    read("display_name", &mut settings.display_name);
    read("workspace", &mut settings.workspace);
    read("provider", &mut settings.provider);
    read("model", &mut settings.model);
    read("api_base", &mut settings.api_base);
    read("api_key", &mut settings.api_key);
    read("locale", &mut settings.locale);
    if settings.locale.is_empty() {
        settings.locale = "zh".to_owned();
    }
    save_settings_file(root, &settings)?;
    let messages = load_messages(root);
    Ok(state_value(root, &settings, &messages).to_string())
}

fn save_settings(body: &str) -> Result<String, String> {
    let root = ensure_dir()?;
    save_settings_at(&root, body)
}

/// Clears the conversation and everything derived from it: messages, tasks
/// and a pending approval. The UI asks before calling this.
fn clear_messages_at(root: &Path) -> Result<String, String> {
    for path in [messages_path(root), tasks_path(root), pending_path(root)] {
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("cannot clear {}: {e}", path.display()))?;
        }
    }
    state_json_at(root)
}

fn clear_messages() -> Result<String, String> {
    let root = ensure_dir()?;
    clear_messages_at(&root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "noop-local-test-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn settings_round_trip() {
        let dir = temp_root("settings");
        let saved = save_settings_at(
            &dir,
            r#"{"display_name":"Jason","model":"claude-sonnet-4-5"}"#,
        )
        .unwrap();
        let value: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(value["settings"]["display_name"], "Jason");
        assert_eq!(value["settings"]["model"], "claude-sonnet-4-5");
        assert!(dir.join("settings.json").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn messages_append_and_clear() {
        let dir = temp_root("messages");
        let state = send_message_at(&dir, r#"{"text":"hello"}"#).unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["text"], "hello");
        assert_eq!(messages[1]["role"], "assistant");

        let cleared = clear_messages_at(&dir).unwrap();
        let value: Value = serde_json::from_str(&cleared).unwrap();
        assert_eq!(value["messages"].as_array().unwrap().len(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn memory_and_routines_round_trip() {
        let dir = temp_root("memory-routines");
        save_memory_at(&dir, r#"{"text":"Prefers Rust and short answers."}"#).unwrap();
        assert_eq!(load_memory(&dir), "Prefers Rust and short answers.");

        let state =
            save_routine_at(&dir, r#"{"name":"Morning","prompt":"Summarize my day."}"#).unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        assert_eq!(value["routines"].as_array().unwrap().len(), 1);
        assert_eq!(value["routines"][0]["id"], "R-0001");
        assert_eq!(value["routines"][0]["name"], "Morning");

        let state = save_routine_at(
            &dir,
            r#"{"id":"R-0001","name":"Morning","prompt":"Summarize today."}"#,
        )
        .unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        assert_eq!(value["routines"].as_array().unwrap().len(), 1);
        assert_eq!(value["routines"][0]["prompt"], "Summarize today.");

        let state = delete_routine_at(&dir, r#"{"id":"R-0001"}"#).unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        assert_eq!(value["routines"].as_array().unwrap().len(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_empty_messages() {
        let dir = temp_root("empty");
        assert!(send_message_at(&dir, r#"{"text":"   "}"#).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn startup_recovers_interrupted_tasks() {
        let dir = temp_root("recover");
        let task = create_task(&dir, "unfinished work".to_owned());
        let state = startup_at(&dir).unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        assert_eq!(value["tasks"][0]["id"], task.id);
        assert_eq!(value["tasks"][0]["status"], "failed");
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "system");

        // A second startup is a no-op: no extra note and no status churn.
        let state = startup_at(&dir).unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        assert_eq!(value["messages"].as_array().unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }
}
