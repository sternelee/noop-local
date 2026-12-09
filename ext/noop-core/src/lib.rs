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

mod github;
mod providers;
mod tools;
mod youtrack;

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
        if route == "/prs/inbox" {
            return prs_inbox_flow().await;
        }
        if route == "/prs/poll" {
            return prs_poll_flow().await;
        }
        if route == "/tickets/inbox" {
            return tickets_inbox_flow().await;
        }
        if route == "/tickets/take" {
            return tickets_take_flow(body).await;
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
        "/prs/watch" => save_pr_watch(body),
        "/prs/unwatch" => remove_pr_watch(body),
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
    /// The YouTrack instance. Empty means the default.
    #[serde(default)]
    youtrack_url: String,
    /// Kept only in this app's data directory (0600 on Unix), like the API
    /// key; when empty, the `YOUTRACK_TOKEN` environment variable is read.
    #[serde(default)]
    youtrack_token: String,
    /// The repositories the agent may merge in, as `owner/name` entries
    /// separated by commas or whitespace. Empty: the agent reviews only and
    /// never merges. Even when listed, a merge runs only on the owner's card.
    #[serde(default)]
    merge_repos: String,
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
            youtrack_url: "https://clareai.myjetbrains.com".to_owned(),
            youtrack_token: String::new(),
            merge_repos: String::new(),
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
    /// The provider/CLI this task was assigned to. Empty means the app's
    /// current provider. A watched PR writes its agent here.
    #[serde(default)]
    pub agent: String,
}

/// A PR the owner explicitly took over. Only these entries are polled.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PrWatch {
    pub id: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub agent: String,
    /// watching | working | waiting | done | error
    pub status: String,
    pub fingerprint: String,
    pub pr_updated: String,
    pub checked: u64,
    pub last_task: u64,
    pub note: String,
    /// The head commit the agent last ran against. A PR whose head has not
    /// moved is not reviewed twice, however many comments it collects.
    pub reviewed_head: String,
    /// The last CI verdict, for the row's note: none | pending | failing |
    /// green. Empty on stores written before this field existed.
    pub ci: String,
    /// The last task this watch created, so an approval waiting on that task
    /// holds back this watch only.
    pub task: String,
}

impl Default for PrWatch {
    fn default() -> Self {
        PrWatch {
            id: String::new(),
            repo: String::new(),
            number: 0,
            title: String::new(),
            url: String::new(),
            agent: String::new(),
            status: "watching".to_owned(),
            fingerprint: String::new(),
            pr_updated: String::new(),
            checked: 0,
            last_task: 0,
            note: String::new(),
            reviewed_head: String::new(),
            ci: String::new(),
            task: String::new(),
        }
    }
}

/// One choice on a waiting card. An option with `run` set executes the
/// card's tool when the owner picks it: an approval's approve, or the merge
/// on a `merge_pull_request` card. Every other option only answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub run: bool,
}

/// The one card waiting for the owner. A `question` (an `ask_user` call, or
/// a merge the agent proposes) asks them to pick an option or answer in
/// their own words; an `approval` gates a tool that runs only once they
/// approve it. Older stores have only the first six fields; `load_pending`
/// fills the rest in as an approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub id: String,
    pub task: String,
    pub tool: String,
    pub args: Value,
    pub summary: String,
    pub created: u64,
    /// approval | question
    #[serde(default)]
    pub kind: String,
    /// The short question on the card. For an approval, the summary.
    #[serde(default)]
    pub question: String,
    /// What the owner can choose between; ids are matched case-insensitively.
    #[serde(default)]
    pub options: Vec<PendingOption>,
    /// The option the model recommends, if any.
    #[serde(default)]
    pub recommendation: Option<String>,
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

fn prs_path(root: &Path) -> PathBuf {
    root.join("prs.json")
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

fn load_prs(root: &Path) -> Vec<PrWatch> {
    fs::read_to_string(prs_path(root))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_prs(root: &Path, prs: &[PrWatch]) -> Result<(), String> {
    write_atomic(
        &prs_path(root),
        &serde_json::to_string_pretty(prs).map_err(|e| e.to_string())?,
    )
}

/// Saves poll results without resurrecting a watch removed while a `gh` call
/// was in flight, and without dropping a watch added in the meantime.
fn save_polled_prs(root: &Path, polled: &[PrWatch]) -> Result<(), String> {
    let current = load_prs(root);
    let current_ids = current
        .iter()
        .map(|watch| watch.id.clone())
        .collect::<Vec<_>>();
    let polled_ids = polled
        .iter()
        .map(|watch| watch.id.clone())
        .collect::<Vec<_>>();
    let mut merged = current
        .into_iter()
        .filter(|watch| !polled_ids.contains(&watch.id))
        .collect::<Vec<_>>();
    merged.extend(
        polled
            .iter()
            .filter(|watch| current_ids.contains(&watch.id))
            .cloned(),
    );
    save_prs(root, &merged)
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
    let text = fs::read_to_string(pending_path(root)).ok()?;
    let mut pending: Pending = serde_json::from_str(&text).ok()?;
    // A card written before options existed is a gated tool with Approve and
    // Deny; it must keep working unchanged.
    if pending.options.is_empty() {
        pending.kind = "approval".to_owned();
        pending.question = pending.summary.clone();
        pending.options = approval_options();
        pending.recommendation = None;
    }
    if pending.kind.is_empty() {
        pending.kind = "approval".to_owned();
    }
    if pending.kind == "approval" {
        // Options written before they carried `run`: Approve still runs
        // the tool.
        for option in &mut pending.options {
            option.run = option.id == "approve";
        }
    }
    Some(pending)
}

/// The two choices on an approval card: Approve runs the tool, Deny does not.
fn approval_options() -> Vec<PendingOption> {
    vec![
        PendingOption {
            id: "approve".to_owned(),
            label: "Approve".to_owned(),
            run: true,
        },
        PendingOption {
            id: "deny".to_owned(),
            label: "Deny".to_owned(),
            run: false,
        },
    ]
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

#[cfg(test)]
fn create_task(root: &Path, title: String) -> Task {
    create_task_for(root, title, String::new())
}

fn create_task_for(root: &Path, title: String, agent: String) -> Task {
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
        agent,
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
        "prs": load_prs(root),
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

    let agent = input
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let root = ensure_dir()?;
    let (settings, task) = {
        let _guard = lock();
        if load_pending(&root).is_some() {
            return Err(pending_waiting_error());
        }
        let task = create_task_for(&root, title_of(text), agent.clone());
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

    if let Err(error) = run_agent(&root, &settings, &task.id, &agent).await {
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

/// Runs one tool call. YouTrack tools are async HTTP calls and await the
/// YouTrack module directly; file and shell tools stay on the blocking pool.
async fn run_tool(settings: &Settings, call: &tools::ToolCall) -> String {
    if tools::is_youtrack(call) {
        return match tools::execute_youtrack(settings, call).await {
            Ok(text) => text,
            Err(error) => format!("tool error: {error}"),
        };
    }
    let call_for_run = call.clone();
    let settings_for_run = settings.clone();
    match blocking(move || tools::execute(&settings_for_run, &call_for_run)).await {
        Ok(Ok(text)) => text,
        Ok(Err(error)) => format!("tool error: {error}"),
        Err(error) => format!("tool task failed: {error}"),
    }
}

/// Runs the model until it answers without a tool call, or stops at an action
/// that needs the owner's approval.
async fn run_agent(
    root: &Path,
    settings: &Settings,
    task: &str,
    agent: &str,
) -> Result<(), String> {
    const MAX_STEPS: usize = 8;
    let settings = {
        let mut chosen = settings.clone();
        if !agent.trim().is_empty() {
            chosen.provider = agent.trim().to_owned();
            // A PR agent chooses its own default model; the HTTP model name
            // from Settings would be invalid for the CLI.
            chosen.model.clear();
            chosen.api_base.clear();
            chosen.api_key.clear();
        }
        chosen
    };
    for _ in 0..MAX_STEPS {
        let messages = {
            let _guard = lock();
            load_messages(root)
        };
        let memory = {
            let _guard = lock();
            load_memory(root)
        };
        let reply = providers::complete(&settings, &messages, &memory).await?;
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

        if call.tool == "ask_user" {
            // A malformed question is a tool error like any other: the model
            // sees why and asks again, and nothing blocks on a card.
            let question = match tools::question(&call) {
                Ok(question) => question,
                Err(error) => {
                    let result = format!("tool error: {error}");
                    let _guard = lock();
                    append_note(
                        root,
                        task,
                        "tool",
                        &format!("{} → {result}", tools::summary(&call)),
                    )?;
                    continue;
                }
            };
            let pending = Pending {
                id: format!("P-{}", &message_id()[2..]),
                task: task.to_owned(),
                tool: call.tool.clone(),
                args: call.args.clone(),
                summary: question.summary,
                created: now_ms(),
                kind: "question".to_owned(),
                question: question.question,
                options: question
                    .options
                    .into_iter()
                    .map(|(id, label)| PendingOption { id, label, run: false })
                    .collect(),
                recommendation: question.recommendation,
            };
            wait_for_owner(root, task, &pending, &decision_note(&settings, &pending.question))?;
            return Ok(());
        }

        if call.tool == "merge_pull_request" {
            // Nothing merges on the agent's word. The call is checked here
            // against the PR as it is now; the card the owner answers is the
            // only way the tool runs, and it checks everything again.
            let args = match tools::merge_args(&call) {
                Ok(args) => args,
                Err(error) => {
                    note_tool_result(root, task, &call, &format!("tool error: {error}"))?;
                    continue;
                }
            };
            let number = args.number;
            let viewed = blocking({
                let repo = args.repo.clone();
                move || github::view(&repo, number)
            })
            .await
            .unwrap_or_else(|error| Err(format!("github task failed: {error}")));
            let snapshot = match viewed {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    note_tool_result(root, task, &call, &format!("tool error: {error}"))?;
                    continue;
                }
            };
            let allowed = github::parse_merge_repos(&settings.merge_repos);
            let refusals = github::merge_refusals(&allowed, &args.repo, &snapshot);
            let refused = if refusals.is_empty() {
                github::head_moved(&args.head, &snapshot.head).err()
            } else {
                Some(github::merge_refusal(&args.repo, args.number, &refusals))
            };
            if let Some(reason) = refused {
                // A refused merge raises no card: the model reads why and
                // stops, and the poller wakes it when CI changes.
                note_tool_result(root, task, &call, &format!("tool error: {reason}"))?;
                continue;
            }
            let pending = merge_card(task, &call, &snapshot, &args.method);
            wait_for_owner(root, task, &pending, &decision_note(&settings, &pending.question))?;
            return Ok(());
        }

        if tools::needs_approval(&call) {
            let summary = tools::summary(&call);
            let pending = Pending {
                id: format!("P-{}", &message_id()[2..]),
                task: task.to_owned(),
                tool: call.tool.clone(),
                args: call.args.clone(),
                summary: summary.clone(),
                created: now_ms(),
                kind: "approval".to_owned(),
                question: summary,
                options: approval_options(),
                recommendation: None,
            };
            let note = if settings.locale.starts_with("zh") {
                format!("需要你的批准：{}", pending.summary)
            } else {
                format!("Needs your approval: {}", pending.summary)
            };
            wait_for_owner(root, task, &pending, &note)?;
            return Ok(());
        }

        let result = run_tool(&settings, &call).await;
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

/// Saves the card as the one waiting, marks its task `waiting` and notes why
/// the run stopped. A second card must never replace the first.
fn wait_for_owner(root: &Path, task: &str, pending: &Pending, note: &str) -> Result<(), String> {
    let _guard = lock();
    if load_pending(root).is_some() {
        return Err(pending_waiting_error());
    }
    save_pending(root, Some(pending))?;
    set_task_status(root, task, "waiting")?;
    append_note(root, task, "system", note)
}

/// What the owner decided on the waiting card.
#[derive(Debug, PartialEq)]
enum Decision {
    /// One of the card's options, by id.
    Option(PendingOption),
    /// Their own words.
    Text(String),
}

/// Resolves the `/approve` body against the card: a `choice` equal to an
/// option id (case-insensitively) picks it, any other non-empty `choice` is
/// free text, and without a `choice` the `approve` flag maps onto an
/// approval's two options.
fn decide(pending: &Pending, choice: &str, approve: bool) -> Result<Decision, String> {
    let choice = choice.trim();
    if !choice.is_empty() {
        if let Some(option) = pending
            .options
            .iter()
            .find(|option| option.id.eq_ignore_ascii_case(choice))
        {
            return Ok(Decision::Option(option.clone()));
        }
        return Ok(Decision::Text(choice.to_owned()));
    }
    let fallback = if approve { "approve" } else { "deny" };
    pending
        .options
        .iter()
        .find(|option| option.id == fallback)
        .cloned()
        .map(Decision::Option)
        .ok_or_else(|| {
            if pending.kind == "question" {
                "choose an option or answer in your own words".to_owned()
            } else {
                "approve or deny the action".to_owned()
            }
        })
}

/// Approves or denies the pending action, or answers its question, and lets
/// the model continue.
async fn approve_flow(body: String) -> Result<String, String> {
    let root = ensure_dir()?;
    approve_at(&root, &body).await
}

async fn approve_at(root: &Path, body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid approval: {e}"))?;
    let id = input.get("id").and_then(Value::as_str).unwrap_or("");
    let approve = input
        .get("approve")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let choice = input.get("choice").and_then(Value::as_str).unwrap_or("");
    let (pending, settings, decision) = {
        let _guard = lock();
        let pending =
            load_pending(root).ok_or_else(|| "no action is waiting for approval".to_owned())?;
        if !id.is_empty() && pending.id != id {
            return Err("that action is no longer waiting".to_owned());
        }
        // Resolve before clearing, so an answer that fits nothing leaves the
        // card on screen.
        let decision = decide(&pending, choice, approve)?;
        save_pending(root, None)?;
        (pending, load_settings(root), decision)
    };
    let zh = settings.locale.starts_with("zh");

    let call = tools::ToolCall {
        tool: pending.tool.clone(),
        args: pending.args.clone(),
    };
    let result = if pending.kind == "question" {
        // A question runs no tool unless the chosen option says so (a merge
        // card's `merge`): the owner's answer is the result, and the tool's
        // output follows it on the next line.
        match decision {
            Decision::Option(option) => {
                let chosen = chose(zh, &option);
                if option.run {
                    format!("{chosen}\n{}", run_tool(&settings, &call).await)
                } else {
                    chosen
                }
            }
            Decision::Text(text) => {
                if zh {
                    format!("你的回答：{text}")
                } else {
                    format!("Your answer: {text}")
                }
            }
        }
    } else {
        let approved = matches!(&decision, Decision::Option(option) if option.run);
        if approved {
            run_tool(&settings, &call).await
        } else {
            let mut result = if zh {
                "你拒绝了这次操作。".to_owned()
            } else {
                "The owner denied this action.".to_owned()
            };
            if let Decision::Text(text) = &decision {
                result.push_str(&if zh {
                    format!(" 意见：{text}")
                } else {
                    format!(" Note: {text}")
                });
            }
            result
        }
    };
    {
        let _guard = lock();
        record_task_pr(root, &pending.task, &call, &result)?;
        let label = if pending.question.is_empty() {
            &pending.summary
        } else {
            &pending.question
        };
        append_note(
            root,
            &pending.task,
            "tool",
            &format!("{label} → {result}"),
        )?;
        set_task_status(root, &pending.task, "active")?;
    }
    let agent = {
        let _guard = lock();
        load_tasks(root)
            .iter()
            .find(|task| task.id == pending.task)
            .map(|task| task.agent.clone())
            .unwrap_or_default()
    };
    if let Err(error) = run_agent(root, &settings, &pending.task, &agent).await {
        let _guard = lock();
        let note = if zh {
            format!("agent 停止：{error}")
        } else {
            format!("The agent stopped: {error}")
        };
        append_note(root, &pending.task, "system", &note)?;
        set_task_status(root, &pending.task, "failed")?;
    }
    state_json_at(root)
}

/// The PR inbox: read-only, and never a reason to poll by itself.
async fn prs_inbox_flow() -> Result<String, String> {
    let list = blocking(github::inbox)
        .await
        .map_err(|e| format!("github task failed: {e}"))??;
    Ok(json!({ "prs": list }).to_string())
}

fn save_pr_watch(body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid PR watch: {e}"))?;
    let repo = input
        .get("repo")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let number = input.get("number").and_then(Value::as_u64).unwrap_or(0);
    let title = input
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let url = input
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let agent = input
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if repo.is_empty() || number == 0 || !url.starts_with("https://github.com/") {
        return Err("a PR watch needs a GitHub repo, number and URL".to_owned());
    }
    if !matches!(agent, "" | "claude-code" | "codex") {
        return Err("unknown PR agent".to_owned());
    }
    let root = ensure_dir()?;
    let id = format!("{repo}#{number}");
    let mut prs = load_prs(&root);
    if let Some(watch) = prs.iter_mut().find(|watch| watch.id == id) {
        watch.title = title.to_owned();
        watch.url = url.to_owned();
        watch.agent = agent.to_owned();
        watch.status = "watching".to_owned();
        watch.note.clear();
    } else {
        prs.push(PrWatch {
            id,
            repo: repo.to_owned(),
            number,
            title: title.to_owned(),
            url: url.to_owned(),
            agent: agent.to_owned(),
            status: "watching".to_owned(),
            ..PrWatch::default()
        });
    }
    save_prs(&root, &prs)?;
    state_json_at(&root)
}

fn remove_pr_watch(body: &str) -> Result<String, String> {
    let input: Value = serde_json::from_str(body).map_err(|e| format!("invalid PR watch: {e}"))?;
    let id = input.get("id").and_then(Value::as_str).unwrap_or("");
    let root = ensure_dir()?;
    let prs = load_prs(&root)
        .into_iter()
        .filter(|watch| watch.id != id)
        .collect::<Vec<_>>();
    save_prs(&root, &prs)?;
    state_json_at(&root)
}

const PR_COOLDOWN_MS: u64 = 5 * 60 * 1000;

/// Polls only the watches the owner explicitly took over. A changed PR wakes
/// its assigned agent as a normal task, so writes and shell commands still go
/// through the approval card. This runs while the app is open; closing it
/// stops the timer because there is no daemon.
async fn prs_poll_flow() -> Result<String, String> {
    let root = ensure_dir()?;
    let settings = {
        let _guard = lock();
        load_settings(&root)
    };
    let (mut watches, pending) = {
        let _guard = lock();
        (load_prs(&root), load_pending(&root))
    };
    if watches.is_empty() {
        return state_json_at(&root);
    }
    let mut changed: Vec<(PrWatch, github::PrSnapshot)> = Vec::new();
    for watch in watches.iter_mut() {
        if watch.status == "done" {
            continue;
        }
        // One approval slot, but it only holds back the watch whose own task
        // is waiting. An unrelated PR must not freeze behind it.
        if pending
            .as_ref()
            .is_some_and(|waiting| !watch.task.is_empty() && waiting.task == watch.task)
        {
            watch.note = "waiting for your approval".to_owned();
            continue;
        }
        if watch.status == "waiting" {
            watch.status = "watching".to_owned();
        }
        let repo = watch.repo.clone();
        let number = watch.number;
        let snapshot = match blocking(move || github::view(&repo, number)).await {
            Ok(result) => result,
            Err(error) => Err(format!("github task failed: {error}")),
        };
        match snapshot {
            Ok(snapshot) => {
                let fingerprint = snapshot.fingerprint();
                watch.checked = now_ms();
                watch.pr_updated = snapshot.updated.clone();
                watch.ci = snapshot.checks_state().label().to_owned();
                watch.note.clear();
                if snapshot.state != "OPEN" {
                    watch.fingerprint = fingerprint;
                    watch.status = "done".to_owned();
                    watch.note = if snapshot.state == "MERGED" {
                        "PR is merged".to_owned()
                    } else {
                        "PR is closed".to_owned()
                    };
                } else if !snapshot.wake_ready() {
                    // CI is still running. The verdict is part of the
                    // fingerprint, so the transition to green or red is what
                    // wakes the agent: do not spend a run guessing mid-CI.
                    watch.status = "watching".to_owned();
                    watch.note = format!("{} · waiting for CI", snapshot.ci_summary());
                } else if watch.fingerprint.is_empty() {
                    // A PR watched for the first time may already need work:
                    // run the assigned agent now, then only on later changes.
                    if changed.is_empty() {
                        watch.fingerprint = fingerprint;
                        watch.reviewed_head = snapshot.head.clone();
                        watch.title = snapshot.title.clone();
                        watch.last_task = now_ms();
                        watch.status = "working".to_owned();
                        changed.push((watch.clone(), snapshot));
                    } else {
                        watch.status = "watching".to_owned();
                        watch.note = "waiting for the previous PR".to_owned();
                    }
                } else if watch.fingerprint != fingerprint
                    && now_ms().saturating_sub(watch.last_task) >= PR_COOLDOWN_MS
                {
                    if changed.is_empty() {
                        watch.fingerprint = fingerprint;
                        watch.reviewed_head = snapshot.head.clone();
                        watch.title = snapshot.title.clone();
                        watch.last_task = now_ms();
                        watch.status = "working".to_owned();
                        changed.push((watch.clone(), snapshot));
                    } else {
                        watch.status = "watching".to_owned();
                        watch.note = "waiting for the previous PR".to_owned();
                    }
                } else if watch.fingerprint != fingerprint {
                    // Keep the old fingerprint so the same change is seen again
                    // after the cooldown, instead of being silently consumed.
                    watch.note = "waiting for the cooldown".to_owned();
                } else {
                    watch.status = "watching".to_owned();
                }
            }
            Err(error) => {
                watch.checked = now_ms();
                watch.status = "error".to_owned();
                watch.note = error;
            }
        }
    }

    {
        let _guard = lock();
        save_polled_prs(&root, &watches)?;
    }

    for (watch, snapshot) in changed {
        let still_watched = {
            let _guard = lock();
            load_prs(&root).iter().any(|saved| saved.id == watch.id)
        };
        if !still_watched {
            continue;
        }
        let task = {
            let _guard = lock();
            let title = format!("PR #{} · {}", watch.number, snapshot.title);
            let task = create_task_for(&root, title, watch.agent.clone());
            set_task_pr(&root, &task.id, &watch.url)?;
            // Record which task this watch started, so an approval waiting on
            // it holds back this watch only.
            let mut prs = load_prs(&root);
            if let Some(saved) = prs.iter_mut().find(|saved| saved.id == watch.id) {
                saved.task = task.id.clone();
                save_prs(&root, &prs)?;
            }
            let prompt = if settings.locale.starts_with("zh") {
                format!(
                    "审查 GitHub PR #{}（{}）：{}\n{}\n\n\
这是你接管的 PR。先判断它该不该合，再决定要不要动手：\n\
1. 用 gh 读 diff、评论和检查结果。CI 状态：{}。\n\
2. 判断：这个改动是否必要、是否最小、是否符合仓库风格？有没有会出问题的地方？\n\
3. 需要修改就做最小修改、跑相关测试、推送；不需要修改就什么都不动。\n\
4. 用 pr_comment 把你的结论写到 PR 上（发现的问题带 file:line，写清你跑了什么、结果如何）。\n\
5. 向 owner 报告：PR 链接、你的判断、测试结果、还有什么没验证。如果你判断这个 PR 可以原样合入，就调用 merge_pull_request，head 用你审查过的 {}：合不合由 owner 在卡片上决定。\n\
被拒绝时（CI 还在跑、有人要求修改、草稿、有冲突、仓库不在可合并列表里）说明原因并停下：CI 变化时会再次唤醒你。\n\
Approve 和 request-changes 是 owner 的决定，不要自己做；合并只通过 merge_pull_request 的卡片。写文件或运行命令前先请求批准。",
                    watch.number,
                    watch.repo,
                    snapshot.title,
                    watch.url,
                    snapshot.ci_summary(),
                    snapshot.head
                )
            } else {
                format!(
                    "Review GitHub PR #{} in {}: {}\n{}\n\n\
This PR was assigned to you. Decide whether it should land before touching it:\n\
1. Read the diff, comments and checks with gh. CI state: {}.\n\
2. Judge it: is the change wanted, minimal and consistent with the codebase? What could go wrong?\n\
3. If it needs work, make the smallest fix, run the relevant tests and push. If it does not, change nothing.\n\
4. Post your verdict on the PR with pr_comment (findings with file:line, what you ran, what came back).\n\
5. Report to the owner: the PR link, your verdict, test results, and anything you could not verify. If your verdict is that the PR should land as it is, call merge_pull_request with the head you reviewed, {}: the owner decides on the card. When it is refused (CI still running, changes requested, a draft, conflicts, the repo not listed), report why and stop; you are woken again when CI changes.\n\
Approving and requesting changes stay the owner's, and merging happens only through the merge_pull_request card. Ask for approval before writing files or running commands.",
                    watch.number,
                    watch.repo,
                    snapshot.title,
                    watch.url,
                    snapshot.ci_summary(),
                    snapshot.head
                )
            };
            append_note(&root, &task.id, "user", &prompt)?;
            task
        };
        let result = run_agent(&root, &settings, &task.id, &watch.agent).await;
        if let Err(error) = result {
            let _guard = lock();
            let note = if settings.locale.starts_with("zh") {
                format!("agent 停止：{error}")
            } else {
                format!("The agent stopped: {error}")
            };
            append_note(&root, &task.id, "system", &note)?;
            set_task_status(&root, &task.id, "failed")?;
        }
        let _guard = lock();
        let waiting = load_pending(&root)
            .map(|pending| pending.task == task.id)
            .unwrap_or(false);
        let mut prs = load_prs(&root);
        if let Some(saved) = prs.iter_mut().find(|saved| saved.id == watch.id) {
            saved.status = if waiting {
                "waiting".to_owned()
            } else {
                "watching".to_owned()
            };
            saved.checked = now_ms();
            save_prs(&root, &prs)?;
        }
    }

    state_json_at(&root)
}

/// The ticket inbox: the owner's unresolved YouTrack tickets, read-only.
async fn tickets_inbox_flow() -> Result<String, String> {
    let settings = {
        let root = ensure_dir()?;
        let _guard = lock();
        load_settings(&root)
    };
    let list = youtrack::inbox(&settings).await?;
    Ok(json!({ "tickets": list }).to_string())
}

/// The prompt a ticket task starts with. The same English steps run in both
/// locales; the owner's language only decides how the agent reports back.
/// The system note that a card waits for the owner, in their language.
fn decision_note(settings: &Settings, question: &str) -> String {
    if settings.locale.starts_with("zh") {
        format!("需要你决定：{question}")
    } else {
        format!("Needs your decision: {question}")
    }
}

/// What the owner chose on a question card, as the model reads it.
fn chose(zh: bool, option: &PendingOption) -> String {
    if zh {
        format!("你选择了 {}：{}。", option.id, option.label)
    } else {
        format!("You chose {}: {}.", option.id, option.label)
    }
}

/// Records a tool result as the run's `tool` note.
fn note_tool_result(
    root: &Path,
    task: &str,
    call: &tools::ToolCall,
    result: &str,
) -> Result<(), String> {
    let _guard = lock();
    append_note(root, task, "tool", &format!("{} → {result}", tools::summary(call)))
}

/// The card a `merge_pull_request` call raises once nothing refuses it: a
/// question with the facts the owner needs and two options. Only `merge` runs
/// the tool, pinned to the head the agent read; `hold` answers and runs
/// nothing. Pure, so it can be checked without a provider or `gh`.
fn merge_card(task: &str, call: &tools::ToolCall, snapshot: &github::PrSnapshot, method: &str) -> Pending {
    let text = |key: &str| {
        call.args
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned()
    };
    let repo = text("repo");
    let number = call.args.get("number").and_then(Value::as_u64).unwrap_or(0);
    let mut pinned = call.args.clone();
    if let Some(object) = pinned.as_object_mut() {
        object.insert("head".to_owned(), Value::String(snapshot.head.clone()));
        object.insert("method".to_owned(), Value::String(method.to_owned()));
    }
    let review = if snapshot.review.is_empty() {
        "none"
    } else {
        snapshot.review.as_str()
    };
    let merge = if snapshot.merge.is_empty() {
        "unknown"
    } else {
        snapshot.merge.as_str()
    };
    let head = github::short_head(&snapshot.head);
    Pending {
        id: format!("P-{}", &message_id()[2..]),
        task: task.to_owned(),
        tool: "merge_pull_request".to_owned(),
        args: pinned,
        summary: format!(
            "{}\nCI: {}\nReview: {review} · Merge state: {merge} · Head {head}\nMerges with --{method}, pinned to this head.",
            snapshot.title,
            snapshot.ci_summary()
        ),
        created: now_ms(),
        kind: "question".to_owned(),
        question: format!("Merge {repo}#{number} now?"),
        options: vec![
            PendingOption {
                id: "merge".to_owned(),
                label: format!("Merge now ({method})"),
                run: true,
            },
            PendingOption {
                id: "hold".to_owned(),
                label: "Hold for now".to_owned(),
                run: false,
            },
        ],
        recommendation: Some("merge".to_owned()),
    }
}

fn takeover_prompt(id: &str, summary: &str, url: &str, language: &str) -> String {
    format!(
        "Implement YouTrack ticket {id}: {summary} ({url}).\n\
\nWork one tool call per reply:\n\
1. youtrack_issue {id}: read the description, comments and current state.\n\
2. Pick the repo from the owner's notes (the memory section). If the ticket does not clearly name one repo, stop and ask the owner with 2-3 options. If the ticket is in the standing backlog, say so and stop.\n\
3. Check the checkout: run_shell \"git status --porcelain && git branch --show-current\" with cwd set to the repo. If it is dirty or not on its default branch, stop and ask the owner.\n\
4. Fetch and create a branch named {id} from origin/<default branch>. Never push to main/master, never force-push, never merge.\n\
5. Implement the change and verify it with the repo's own commands (see its AGENTS.md). Every write_file and run_shell waits for the owner's approval.\n\
6. Commit and open the pull request with open_pull_request: title \"[{id}] type(scope): subject\", English, not draft.\n\
7. Post the PR URL on the ticket with youtrack_comment, then move it to \"2.2 Code Review\" with youtrack_state. Skip the state change if the ticket is already there or is an Epic.\n\
8. Report to the owner: PR link, what changed, test results. Merging is the owner's decision.\n\
\nThe owner reads {language}; report to them in their language."
    )
}

/// Takes over one ticket: creates a task for the chosen agent with the
/// takeover steps as its first message, and runs it like a sent message.
/// Like `/message`, this refuses while an approval is pending: there is one
/// approval slot.
async fn tickets_take_flow(body: String) -> Result<String, String> {
    let input: Value = serde_json::from_str(&body).map_err(|e| format!("invalid request: {e}"))?;
    let id = youtrack::valid_id(input.get("id").and_then(Value::as_str).unwrap_or(""))?.to_owned();
    let summary = input
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let agent = input
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if !matches!(agent.as_str(), "" | "claude-code" | "codex") {
        return Err("unknown ticket agent".to_owned());
    }
    let root = ensure_dir()?;
    let settings = {
        let _guard = lock();
        load_settings(&root)
    };
    let task = {
        let _guard = lock();
        if load_pending(&root).is_some() {
            return Err(pending_waiting_error());
        }
        let task = create_task_for(&root, format!("{id} · {summary}"), agent.clone());
        let url = format!("{}/issue/{id}", youtrack::instance_url(&settings));
        let language = if settings.locale.starts_with("zh") {
            "Chinese"
        } else if settings.locale.starts_with("en") {
            "English"
        } else {
            settings.locale.trim()
        };
        let prompt = takeover_prompt(&id, &summary, &url, language);
        append_note(&root, &task.id, "user", &prompt)?;
        task
    };
    if settings.provider.trim().is_empty() && agent.is_empty() {
        // No provider and no picked agent: the unconfigured stub answers, as
        // for a sent message. A picked CLI runs regardless of the provider.
        // The unconfigured stub answers, as for a sent message.
        let reply = providers::stub_reply(&settings, &load_messages(&root));
        let _guard = lock();
        append_note(&root, &task.id, "system", &reply)?;
        set_task_status(&root, &task.id, "done")?;
        return state_json_at(&root);
    }
    // The picked agent chooses its own CLI; with no provider configured the
    // local stub already answered above.
    let run_as = agent.as_str();
    if let Err(error) = run_agent(&root, &settings, &task.id, run_as).await {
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
    let (text, agent) = {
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
        let text = load_messages(&root)
            .into_iter()
            .rev()
            .find(|message| message.role == "user" && message.task == id)
            .map(|message| message.text)
            .ok_or_else(|| "that task has no message to retry".to_owned())?;
        (text, task.agent)
    };
    message_flow(json!({ "text": text, "agent": agent }).to_string()).await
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
    read("youtrack_url", &mut settings.youtrack_url);
    read("youtrack_token", &mut settings.youtrack_token);
    read("merge_repos", &mut settings.merge_repos);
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
            r#"{"display_name":"Jason","model":"claude-sonnet-4-5","merge_repos":"ACME/App, team/x"}"#,
        )
        .unwrap();
        let value: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(value["settings"]["display_name"], "Jason");
        assert_eq!(value["settings"]["model"], "claude-sonnet-4-5");
        assert_eq!(value["settings"]["merge_repos"], "ACME/App, team/x");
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
    fn pr_watches_round_trip_with_their_agent() {
        let dir = temp_root("pr-watch");
        let watch = PrWatch {
            id: "acme/app#42".to_owned(),
            repo: "acme/app".to_owned(),
            number: 42,
            title: "Fix login".to_owned(),
            url: "https://github.com/acme/app/pull/42".to_owned(),
            agent: "codex".to_owned(),
            status: "watching".to_owned(),
            ..PrWatch::default()
        };
        save_prs(&dir, &[watch]).unwrap();
        let loaded = load_prs(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "acme/app#42");
        assert_eq!(loaded[0].agent, "codex");
        assert_eq!(loaded[0].status, "watching");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_finished_poll_does_not_resurrect_a_removed_watch() {
        let dir = temp_root("pr-poll-merge");
        let old = PrWatch {
            id: "acme/app#1".to_owned(),
            repo: "acme/app".to_owned(),
            number: 1,
            ..PrWatch::default()
        };
        save_prs(&dir, &[]).unwrap();
        // The old watch was stopped while gh was in flight.
        save_polled_prs(&dir, std::slice::from_ref(&old)).unwrap();
        assert!(load_prs(&dir).is_empty());

        // A watch added during the poll is kept.
        let added = PrWatch {
            id: "acme/app#2".to_owned(),
            repo: "acme/app".to_owned(),
            number: 2,
            ..PrWatch::default()
        };
        save_prs(&dir, std::slice::from_ref(&added)).unwrap();
        save_polled_prs(&dir, &[]).unwrap();
        assert_eq!(load_prs(&dir)[0].id, added.id);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_task_can_be_assigned_to_an_agent() {
        let dir = temp_root("task-agent");
        let task = create_task_for(&dir, "PR #42".to_owned(), "claude-code".to_owned());
        assert_eq!(task.agent, "claude-code");
        assert_eq!(load_tasks(&dir)[0].agent, "claude-code");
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

    fn question_pending(task: &str) -> Pending {
        Pending {
            id: "P-1".to_owned(),
            task: task.to_owned(),
            tool: "ask_user".to_owned(),
            args: json!({"question": "Merge acme/app#42 now?"}),
            summary: "CI is green.".to_owned(),
            created: 1,
            kind: "question".to_owned(),
            question: "Merge acme/app#42 now?".to_owned(),
            options: vec![
                PendingOption {
                    id: "A".to_owned(),
                    label: "Merge now (squash)".to_owned(),
                    run: false,
                },
                PendingOption {
                    id: "B".to_owned(),
                    label: "Wait for Dan's review".to_owned(),
                    run: false,
                },
            ],
            recommendation: Some("A".to_owned()),
        }
    }

    fn approval_pending(task: &str) -> Pending {
        Pending {
            id: "P-1".to_owned(),
            task: task.to_owned(),
            tool: "write_file".to_owned(),
            args: json!({"path": "note.txt", "content": "approved"}),
            summary: "write_file · note.txt · 8 bytes".to_owned(),
            created: 1,
            kind: "approval".to_owned(),
            question: "write_file · note.txt · 8 bytes".to_owned(),
            options: approval_options(),
            recommendation: None,
        }
    }

    /// English settings over a workspace inside `dir`, so tool results and
    /// notes read the same in every test environment.
    fn english_settings(dir: &Path) -> Settings {
        Settings {
            workspace: dir.join("workspace").display().to_string(),
            locale: "en".to_owned(),
            ..Settings::default()
        }
    }

    /// A task left `waiting` on `pending`, as the agent loop leaves it.
    fn waiting_on(dir: &Path, pending: &Pending) {
        fs::create_dir_all(dir.join("workspace")).unwrap();
        save_settings_file(dir, &english_settings(dir)).unwrap();
        create_task(dir, "Merge the PR".to_owned());
        set_task_status(dir, &pending.task, "waiting").unwrap();
        save_pending(dir, Some(pending)).unwrap();
    }

    fn tool_notes(dir: &Path) -> Vec<String> {
        load_messages(dir)
            .into_iter()
            .filter(|message| message.role == "tool")
            .map(|message| message.text)
            .collect()
    }

    #[test]
    fn an_old_pending_record_loads_as_an_approval_card() {
        let dir = temp_root("pending-old");
        let old = r#"{"id":"P-1","task":"T-0001","tool":"run_shell","args":{"command":"ls"},"summary":"run_shell · ls · cwd .","created":1}"#;
        write_atomic(&pending_path(&dir), old).unwrap();

        let pending = load_pending(&dir).unwrap();
        assert_eq!(pending.kind, "approval");
        assert_eq!(pending.question, "run_shell · ls · cwd .");
        assert_eq!(pending.summary, "run_shell · ls · cwd .");
        assert_eq!(pending.options.len(), 2);
        assert_eq!(pending.options[0].id, "approve");
        assert_eq!(pending.options[0].label, "Approve");
        assert_eq!(pending.options[1].id, "deny");
        assert_eq!(pending.options[1].label, "Deny");
        assert!(pending.recommendation.is_none());

        // Saving writes the new shape, which loads back unchanged.

        save_pending(&dir, Some(&pending)).unwrap();
        let again = load_pending(&dir).unwrap();
        assert_eq!(again.kind, "approval");
        assert_eq!(again.options.len(), 2);
        assert_eq!(again.question, "run_shell · ls · cwd .");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_decision_is_resolved_against_the_cards_options() {
        let question = question_pending("T-0001");
        let b = PendingOption {
            id: "B".to_owned(),
            label: "Wait for Dan's review".to_owned(),
            run: false,
        };
        // Option ids match case-insensitively, and the choice is trimmed.
        assert_eq!(decide(&question, "B", false).unwrap(), Decision::Option(b.clone()));
        assert_eq!(decide(&question, "  b ", true).unwrap(), Decision::Option(b));
        assert_eq!(
            decide(&question, "Ask Dan first", false).unwrap(),
            Decision::Text("Ask Dan first".to_owned())
        );
        // The approve flag only knows an approval's two options.
        assert!(decide(&question, "", true).is_err());

        let approval = approval_pending("T-0001");
        let approve = approval.options[0].clone();
        let deny = approval.options[1].clone();
        assert_eq!(decide(&approval, "", true).unwrap(), Decision::Option(approve.clone()));
        assert_eq!(decide(&approval, "", false).unwrap(), Decision::Option(deny));
        assert_eq!(decide(&approval, "Approve", false).unwrap(), Decision::Option(approve));
        assert_eq!(
            decide(&approval, "not yet", true).unwrap(),
            Decision::Text("not yet".to_owned())
        );
    }

    #[tokio::test]
    async fn choosing_an_option_records_the_choice_and_resumes_the_agent() {
        let dir = temp_root("choose-option");
        waiting_on(&dir, &question_pending("T-0001"));

        let state = approve_at(&dir, r#"{"id":"P-1","choice":"B"}"#)
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&state).unwrap();
        assert!(value["pending"].is_null());
        assert_eq!(value["tasks"][0]["status"], "done");
        assert_eq!(
            tool_notes(&dir),
            ["Merge acme/app#42 now? → You chose B: Wait for Dan's review."]
        );
        // The run resumed: the provider (the unconfigured stub) answered.
        assert!(load_messages(&dir).iter().any(|message| message.role == "assistant"));
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_approve_flag_still_runs_the_tool() {
        let dir = temp_root("approve-flag");
        waiting_on(&dir, &approval_pending("T-0001"));

        approve_at(&dir, r#"{"id":"P-1","approve":true}"#)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("workspace/note.txt")).unwrap(),
            "approved"
        );
        assert_eq!(
            tool_notes(&dir),
            ["write_file · note.txt · 8 bytes → wrote 8 bytes to note.txt"]
        );
        assert!(load_pending(&dir).is_none());
        assert_eq!(load_tasks(&dir)[0].status, "done");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_choice_matching_no_option_is_the_owners_answer() {
        let dir = temp_root("free-answer");
        waiting_on(&dir, &question_pending("T-0001"));

        approve_at(&dir, r#"{"id":"P-1","choice":"Ask Dan first, then merge."}"#)
            .await
            .unwrap();
        assert_eq!(
            tool_notes(&dir),
            ["Merge acme/app#42 now? → Your answer: Ask Dan first, then merge."]
        );
        assert_eq!(load_tasks(&dir)[0].status, "done");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn free_text_on_an_approval_is_a_denial_with_a_note() {
        let dir = temp_root("deny-note");
        waiting_on(&dir, &approval_pending("T-0001"));

        approve_at(&dir, r#"{"id":"P-1","choice":"not in this release"}"#)
            .await
            .unwrap();
        assert!(!dir.join("workspace/note.txt").exists());
        assert_eq!(
            tool_notes(&dir),
            ["write_file · note.txt · 8 bytes → The owner denied this action. Note: not in this release"]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_answer_that_fits_nothing_leaves_the_card_waiting() {
        let dir = temp_root("unanswered");
        waiting_on(&dir, &question_pending("T-0001"));

        let error = approve_at(&dir, r#"{"id":"P-1","approve":true}"#)
            .await
            .unwrap_err();
        assert_eq!(error, "choose an option or answer in your own words");
        assert_eq!(load_pending(&dir).unwrap().id, "P-1");
        assert_eq!(load_tasks(&dir)[0].status, "waiting");
        assert!(tool_notes(&dir).is_empty());
        let _ = fs::remove_dir_all(dir);
    }
    fn merge_snapshot() -> github::PrSnapshot {
        github::PrSnapshot {
            title: "Fix the login test".to_owned(),
            updated: "t".to_owned(),
            state: "OPEN".to_owned(),
            head: "abc123def456789".to_owned(),
            review: "APPROVED".to_owned(),
            merge: "CLEAN".to_owned(),
            mergeable: "MERGEABLE".to_owned(),
            draft: false,
            checks: vec![github::CheckRun {
                name: "ci".to_owned(),
                state: "SUCCESS".to_owned(),
            }],
        }
    }

    fn merge_call() -> tools::ToolCall {
        tools::ToolCall {
            tool: "merge_pull_request".to_owned(),
            args: json!({"repo": "acme/app", "number": 42, "head": "abc123def456789", "method": "Squash"}),
        }
    }

    /// A merge card whose tool is swapped for a shell command the test can
    /// run without `gh`: only the card's mechanics are under test here.
    fn merge_question(task: &str, command: &str) -> Pending {
        let mut pending = merge_card(task, &merge_call(), &merge_snapshot(), "squash");
        pending.id = "P-1".to_owned();
        pending.created = 1;
        pending.tool = "run_shell".to_owned();
        pending.args = json!({"command": command});
        pending
    }

    #[test]
    fn merge_card_shows_the_facts_pins_the_head_and_lets_only_merge_run() {
        let pending = merge_card("T-0001", &merge_call(), &merge_snapshot(), "squash");
        assert_eq!(pending.task, "T-0001");
        assert_eq!(pending.kind, "question");
        assert_eq!(pending.tool, "merge_pull_request");
        assert_eq!(pending.question, "Merge acme/app#42 now?");
        assert_eq!(
            pending.summary,
            "Fix the login test\nCI: 1 checks passed\nReview: APPROVED · Merge state: CLEAN · Head abc123def\nMerges with --squash, pinned to this head."
        );
        // The card carries the resolved method and the full head, so the
        // tool that runs after the click needs nothing more from the model.
        assert_eq!(
            pending.args,
            json!({"repo": "acme/app", "number": 42, "head": "abc123def456789", "method": "squash"})
        );
        let options: Vec<(&str, &str, bool)> = pending
            .options
            .iter()
            .map(|option| (option.id.as_str(), option.label.as_str(), option.run))
            .collect();
        assert_eq!(
            options,
            vec![("merge", "Merge now (squash)", true), ("hold", "Hold for now", false)]
        );
        assert_eq!(pending.recommendation.as_deref(), Some("merge"));

        // A missing fact reads as none / unknown, never as a verdict.
        let mut bare = merge_snapshot();
        bare.review.clear();
        bare.merge.clear();
        let card = merge_card("T-0001", &merge_call(), &bare, "rebase");
        assert!(card.summary.contains("Review: none · Merge state: unknown · Head abc123def"));
        assert_eq!(card.options[0].label, "Merge now (rebase)");
    }

    #[tokio::test]
    async fn choosing_merge_on_a_question_card_runs_the_tool() {
        let dir = temp_root("merge-run");
        waiting_on(&dir, &merge_question("T-0001", "echo merged"));

        approve_at(&dir, r#"{"id":"P-1","choice":"merge"}"#)
            .await
            .unwrap();
        assert_eq!(
            tool_notes(&dir),
            ["Merge acme/app#42 now? → You chose merge: Merge now (squash).\nexit 0\nmerged\n"]
        );
        assert!(load_pending(&dir).is_none());
        assert_eq!(load_tasks(&dir)[0].status, "done");
        let _ = fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn holding_on_a_merge_card_runs_nothing() {
        let dir = temp_root("merge-hold");
        waiting_on(&dir, &merge_question("T-0001", "touch ran.txt"));

        approve_at(&dir, r#"{"id":"P-1","choice":"hold"}"#)
            .await
            .unwrap();
        assert!(!dir.join("workspace/ran.txt").exists());
        assert_eq!(
            tool_notes(&dir),
            ["Merge acme/app#42 now? → You chose hold: Hold for now."]
        );
        assert_eq!(load_tasks(&dir)[0].status, "done");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_approval_card_written_before_run_still_runs_its_tool() {
        let dir = temp_root("pending-old-run");
        let old = r#"{"id":"P-1","task":"T-0001","tool":"run_shell","args":{"command":"ls"},"summary":"run_shell · ls · cwd .","created":1,"kind":"approval","question":"run_shell · ls · cwd .","options":[{"id":"approve","label":"Approve"},{"id":"deny","label":"Deny"}]}"#;
        write_atomic(&pending_path(&dir), old).unwrap();
        let pending = load_pending(&dir).unwrap();
        assert!(pending.options[0].run);
        assert!(!pending.options[1].run);
        let _ = fs::remove_dir_all(dir);
    }
}
