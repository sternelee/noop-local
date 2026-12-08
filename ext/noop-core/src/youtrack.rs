//! YouTrack tickets through the REST API, with the token kept in Settings or
//! the environment. Reads (`inbox`, `search`, `issue`) are what the model's
//! read-only tools call; `comment` and `set_state` write, so the tool layer
//! asks the owner first. The token never appears in errors or tool output.

use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Settings;

const DEFAULT_URL: &str = "https://clareai.myjetbrains.com";

/// States in which a ticket is worth the owner's attention right now. They
/// mirror the workflow of the configured YouTrack project.
const ACTIONABLE_STATES: &[&str] = &["1. Open", "2.1 In Progress"];

/// The states `set_state` accepts, mirroring the ticket workflow.
const KNOWN_STATES: &[&str] = &[
    "0. Waiting for Requirements",
    "1. Open",
    "2.1 In Progress",
    "2.2 Code Review",
    "5.2 QA Passed",
    "6.1 Ready for Release",
    "6.2 Ready for Deployment",
    "7. Released To Production(MT-PROD)",
    "Resolved",
    "Closed",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Ticket {
    pub id: String,
    pub summary: String,
    pub state: String,
    /// Whether the state is one the owner should act on now.
    #[serde(default)]
    pub actionable: bool,
    pub updated: String,
    pub project: String,
    pub url: String,
}

/// The instance URL without a trailing slash. An empty setting means the
/// default instance.
pub(crate) fn instance_url(settings: &Settings) -> String {
    let url = settings.youtrack_url.trim().trim_end_matches('/');
    if url.is_empty() {
        DEFAULT_URL.to_owned()
    } else {
        url.to_owned()
    }
}

/// The token from Settings, or the `YOUTRACK_TOKEN` environment variable when
/// the setting is empty. The value itself is never part of an error.
fn token(settings: &Settings) -> Result<String, String> {
    let from_settings = settings.youtrack_token.trim();
    if !from_settings.is_empty() {
        return Ok(from_settings.to_owned());
    }
    if let Ok(from_env) = std::env::var("YOUTRACK_TOKEN") {
        let from_env = from_env.trim().to_owned();
        if !from_env.is_empty() {
            return Ok(from_env);
        }
    }
    Err("no YouTrack token: add it in Settings → YouTrack or export YOUTRACK_TOKEN".to_owned())
}

/// Ticket ids become URL path segments and branch names, so only admit a
/// conservative alphabet.
pub(crate) fn valid_id(id: &str) -> Result<&str, String> {
    let id = id.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("invalid ticket id: {id}"));
    }
    Ok(id)
}

/// Percent-encoding for a query value: unreserved characters stay, spaces
/// become `%20` (YouTrack's query language reads `+` as a literal).
fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The REST base: the instance URL plus `/api`.
fn api_base(settings: &Settings) -> String {
    format!("{}/api", instance_url(settings))
}

fn api_error(status: u16, body: &str) -> String {
    let detail: String = body.trim().chars().take(400).collect();
    if detail.is_empty() {
        format!("YouTrack answered HTTP {status}")
    } else {
        format!("YouTrack answered HTTP {status}: {detail}")
    }
}

async fn get(settings: &Settings, url: String) -> Result<String, String> {
    let request = HttpRequest::get(url)
        .header("accept", "application/json")
        .header("authorization", format!("Bearer {}", token(settings)?));
    let response = fetch(request).await.map_err(|e| format!("network: {e}"))?;
    let text = response.text();
    if !response.ok() {
        return Err(api_error(response.status(), &text));
    }
    Ok(text)
}

async fn post(settings: &Settings, url: String, body: Value) -> Result<String, String> {
    let request = HttpRequest::post(
        url,
        serde_json::to_vec(&body).map_err(|e| format!("invalid request: {e}"))?,
    )
    .header("content-type", "application/json")
    .header("accept", "application/json")
    .header("authorization", format!("Bearer {}", token(settings)?));
    let response = fetch(request).await.map_err(|e| format!("network: {e}"))?;
    let text = response.text();
    if !response.ok() {
        return Err(api_error(response.status(), &text));
    }
    Ok(text)
}

/// The custom field named `name`, as a display string (its value's name).
fn field_name(row: &Value, name: &str) -> String {
    row.get("customFields")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|field| {
            field
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|field_name| field_name == name)
        })
        .and_then(|field| field.get("value"))
        .and_then(|value| value.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// A YouTrack timestamp as `YYYY-MM-DDTHH:MM:SS` (UTC). YouTrack returns epoch
/// milliseconds (or seconds); a string is kept as it is.
fn timestamp(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    let Some(number) = value.as_i64() else {
        return String::new();
    };
    let millis = if number > 100_000_000_000 {
        number
    } else {
        number * 1000
    };
    let seconds = millis.div_euclid(1000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let clock = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        clock / 3600,
        (clock % 3600) / 60,
        clock % 60
    )
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Parses an issues response into tickets, skipping rows without a readable
/// id. `youtrack_url` builds each ticket's URL; the query already ran against
/// the matching API base.
pub(crate) fn parse_inbox(raw: &str, youtrack_url: &str) -> Result<Vec<Ticket>, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid YouTrack response: {e}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "YouTrack returned no issue list".to_owned())?;
    let mut tickets = rows
        .iter()
        .filter_map(|row| {
            let id = row.get("idReadable")?.as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let id = id.to_owned();
            let state = field_name(row, "State");
            Some(Ticket {
                url: format!("{youtrack_url}/issue/{id}"),
                summary: row
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                actionable: is_actionable(&state),
                state,
                updated: row.get("updated").map(timestamp).unwrap_or_default(),
                project: row
                    .get("project")
                    .and_then(|project| project.get("shortName"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                id,
            })
        })
        .collect::<Vec<_>>();
    tickets.sort_by(|a, b| b.updated.cmp(&a.updated));
    Ok(tickets)
}

/// Whether a ticket state means the ticket is actionable for the owner.
pub(crate) fn is_actionable(state: &str) -> bool {
    ACTIONABLE_STATES.contains(&state)
}

/// The tickets assigned to the owner and still unresolved.
pub(crate) async fn inbox(settings: &Settings) -> Result<Vec<Ticket>, String> {
    let raw = get(settings, inbox_url(settings)).await?;
    parse_inbox(&raw, &instance_url(settings))
}

/// The inbox request: the owner's unresolved tickets, newest fields only.
fn inbox_url(settings: &Settings) -> String {
    format!(
        "{}/issues?query=assignee%3Ame%20%23Unresolved&fields=idReadable,summary,updated,project(shortName),customFields(name,value(name))&$top=100",
        api_base(settings)
    )
}

/// A free-text issue search, for the model's `youtrack_search` tool.
pub(crate) async fn search(settings: &Settings, query: &str) -> Result<Vec<Ticket>, String> {
    let raw = get(settings, search_url(settings, query)).await?;
    parse_inbox(&raw, &instance_url(settings))
}

/// The search request; the query is URL-encoded for YouTrack's query language.
fn search_url(settings: &Settings, query: &str) -> String {
    format!(
        "{}/issues?query={}&fields=idReadable,summary,updated,project(shortName),customFields(name,value(name))&$top=50",
        api_base(settings),
        url_encode(query.trim())
    )
}

/// Renders one issue response as markdown for the model: header, fields,
/// description and the comments that are not deleted.
fn render_issue(value: &Value) -> String {
    let id = value.get("idReadable").and_then(Value::as_str).unwrap_or("");
    let summary = value.get("summary").and_then(Value::as_str).unwrap_or("");
    let project = value
        .get("project")
        .map(|project| {
            let short = project.get("shortName").and_then(Value::as_str).unwrap_or("");
            let name = project.get("name").and_then(Value::as_str).unwrap_or("");
            if short.is_empty() {
                name.to_owned()
            } else if name.is_empty() || name == short {
                short.to_owned()
            } else {
                format!("{short} ({name})")
            }
        })
        .unwrap_or_default();
    let state = field_name(value, "State");
    let reporter = value
        .get("reporter")
        .and_then(|reporter| reporter.get("fullName"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let updated = value.get("updated").map(timestamp).unwrap_or_default();
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();

    let mut out = format!("# {id} · {summary}\n\n");
    out.push_str(&format!("- Project: {project}\n"));
    if !state.is_empty() {
        out.push_str(&format!("- State: {state}\n"));
    }
    if !reporter.is_empty() {
        out.push_str(&format!("- Reporter: {reporter}\n"));
    }
    if !updated.is_empty() {
        let date: String = updated.chars().take(10).collect();
        out.push_str(&format!("- Updated: {date}\n"));
    }

    if !description.is_empty() {
        out.push_str("\n## Description\n\n");
        out.push_str(&description);
        out.push('\n');
    }

    let fields = ["Type", "Priority", "Sprint", "Assignee", "Modules"]
        .iter()
        .map(|name| (name, field_name(value, name)))
        .filter(|(_, value)| !value.is_empty())
        .collect::<Vec<_>>();
    if !fields.is_empty() {
        out.push_str("\n## Fields\n\n");
        for (name, value) in fields {
            out.push_str(&format!("- {name}: {value}\n"));
        }
    }

    let comments = value
        .get("comments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|comment| !comment.get("deleted").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|comment| {
            let text = comment.get("text").and_then(Value::as_str)?.trim();
            if text.is_empty() {
                return None;
            }
            let author = comment
                .get("author")
                .and_then(|author| author.get("fullName"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            let created = comment
                .get("created")
                .map(timestamp)
                .unwrap_or_default()
                .chars()
                .take(10)
                .collect::<String>();
            Some(format!("### {author} · {created}\n\n{text}\n"))
        })
        .collect::<Vec<_>>();
    if !comments.is_empty() {
        out.push_str("\n## Comments\n\n");
        out.push_str(&comments.join("\n"));
    }

    truncate(out, 24_000)
}

/// The request for one issue: the fields the renderer reads.
fn issue_url(settings: &Settings, id: &str) -> Result<String, String> {
    let id = valid_id(id)?;
    Ok(format!(
        "{api}/issues/{id}?fields=idReadable,summary,description,updated,project(shortName,name),reporter(fullName),customFields(name,value(name)),comments(text,author(fullName),created,deleted)",
        api = api_base(settings)
    ))
}

/// One issue rendered as markdown for the model: header, non-empty fields,
/// description, live comments.
pub(crate) async fn issue(settings: &Settings, id: &str) -> Result<String, String> {
    let raw = get(settings, issue_url(settings, id)?).await?;
    let value: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid YouTrack response: {e}"))?;
    Ok(render_issue(&value))
}

/// Adds a comment. Returns what happened, for the tool result.
pub(crate) async fn comment(
    settings: &Settings,
    id: &str,
    text: &str,
) -> Result<String, String> {
    let id = valid_id(id)?;
    if text.trim().is_empty() {
        return Err("a comment needs text".to_owned());
    }
    let url = format!("{}/issues/{id}/comments", api_base(settings));
    post(settings, url, json!({ "text": text })).await?;
    Ok(format!("comment added to {id}"))
}

/// The update payload for moving a ticket to another state.
fn state_payload(state: &str) -> Value {
    json!({
        "customFields": [{
            "name": "State",
            "$type": "StateIssueCustomField",
            "value": { "name": state, "$type": "StateBundleElement" }
        }]
    })
}

/// Whether `set_state` accepts this state.
fn known_state(state: &str) -> bool {
    KNOWN_STATES.contains(&state.trim())
}

/// Moves a ticket to one of the known workflow states.
pub(crate) async fn set_state(
    settings: &Settings,
    id: &str,
    state: &str,
) -> Result<String, String> {
    let id = valid_id(id)?;
    let state = state.trim();
    if !known_state(state) {
        return Err(format!(
            "unknown state {state:?}; use one of: {}",
            KNOWN_STATES.join(", ")
        ));
    }
    let url = format!("{}/issues/{id}", api_base(settings));
    post(settings, url, state_payload(state)).await?;
    Ok(format!("{id} moved to {state}"))
}

fn truncate(mut text: String, limit: usize) -> String {
    if text.chars().count() > limit {
        text = text.chars().take(limit).collect::<String>();
        text.push_str("\n… (truncated)");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(url: &str, token_value: &str) -> Settings {
        Settings {
            youtrack_url: url.to_owned(),
            youtrack_token: token_value.to_owned(),
            ..Settings::default()
        }
    }

    #[test]
    fn parses_the_inbox_shape_and_sorts_by_updated() {
        // YouTrack sends `updated` as epoch milliseconds; a string is accepted too.
        let raw = r#"[
            {"idReadable":"WATI-2","summary":"Older","updated":1767225600000,"project":{"shortName":"WATI"}},
            {"idReadable":"WATI-1","summary":"Newer","updated":1767398400000,"project":{"shortName":"WATI"},"customFields":[{"name":"State","value":{"name":"2.1 In Progress"}}]},
            {"summary":"No id, skipped"}
        ]"#;
        let list = parse_inbox(raw, "https://yt.example").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "WATI-1");
        assert_eq!(list[0].state, "2.1 In Progress");
        assert!(list[0].actionable);
        assert!(!list[1].actionable);
        assert_eq!(
            list[0].url,
            "https://yt.example/issue/WATI-1"
        );
        assert_eq!(list[1].id, "WATI-2");
        assert_eq!(list[1].state, "");
        assert_eq!(list[0].project, "WATI");
        assert_eq!(list[0].updated, "2026-01-03T00:00:00");
        assert_eq!(list[1].updated, "2026-01-01T00:00:00");
    }

    #[test]
    fn timestamps_accept_milliseconds_seconds_and_strings() {
        assert_eq!(timestamp(&json!(1767323045000i64)), "2026-01-02T03:04:05");
        assert_eq!(timestamp(&json!(1767323045i64)), "2026-01-02T03:04:05");
        assert_eq!(
            timestamp(&json!("2026-01-02T03:04:05.000")),
            "2026-01-02T03:04:05.000"
        );
        assert_eq!(timestamp(&Value::Null), "");
    }

    #[test]
    fn a_row_without_state_keeps_an_empty_state() {
        let raw = r#"[{"idReadable":"WATI-9","summary":"Bare","updated":"2026-01-02T00:00:00.000"}]"#;
        let list = parse_inbox(raw, "https://yt.example").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, "");
        assert!(!is_actionable(&list[0].state));
        assert!(is_actionable("1. Open"));
        assert!(is_actionable("2.1 In Progress"));
        assert!(!is_actionable("2.2 Code Review"));
    }

    #[test]
    fn renders_an_issue_and_skips_deleted_comments() {
        let raw = r#"{
            "idReadable":"WATI-7",
            "summary":"Fix the login test",
            "description":"The login test fails on CI.",
            "updated":"2026-01-02T03:04:05.000",
            "project":{"shortName":"WATI","name":"WaTI"},
            "reporter":{"fullName":"Jane Doe"},
            "customFields":[
                {"name":"State","value":{"name":"2.2 Code Review"}},
                {"name":"Type","value":{"name":"Bug"}},
                {"name":"Priority","value":{"name":"Major"}},
                {"name":"Sprint","value":null}
            ],
            "comments":[
                {"text":"Looks good.","author":{"fullName":"John Roe"},"created":"2026-01-02T04:00:00.000","deleted":false},
                {"text":"Never mind.","author":{"fullName":"Jane Doe"},"created":"2026-01-02T05:00:00.000","deleted":true}
            ]
        }"#;
        let value: Value = serde_json::from_str(raw).unwrap();
        let rendered = render_issue(&value);
        assert!(rendered.contains("# WATI-7 · Fix the login test"));
        assert!(rendered.contains("State: 2.2 Code Review"));
        assert!(rendered.contains("Reporter: Jane Doe"));
        assert!(rendered.contains("WATI (WaTI)"));
        assert!(rendered.contains("## Description"));
        assert!(rendered.contains("fails on CI"));
        assert!(rendered.contains("Type: Bug"));
        assert!(rendered.contains("Priority: Major"));
        assert!(!rendered.contains("Sprint:"));
        assert!(rendered.contains("John Roe"));
        assert!(rendered.contains("Looks good."));
        assert!(!rendered.contains("Never mind."));
    }

    #[test]
    fn state_payload_names_the_youtrack_types() {
        let payload = state_payload("2.2 Code Review");
        let field = &payload["customFields"][0];
        assert_eq!(field["name"], "State");
        assert_eq!(field["$type"], "StateIssueCustomField");
        assert_eq!(field["value"]["name"], "2.2 Code Review");
        assert_eq!(field["value"]["$type"], "StateBundleElement");
    }

    #[test]
    fn known_states_cover_the_workflow() {
        assert!(known_state("2.2 Code Review"));
        assert!(known_state("Closed"));
        assert!(known_state("7. Released To Production(MT-PROD)"));
        assert!(!known_state("Bogus"));
    }

    #[test]
    fn ticket_ids_are_validated() {
        assert!(valid_id("WATI-34997").is_ok());
        assert!(valid_id("bad id").is_err());
        assert!(valid_id("../etc").is_err());
        assert!(valid_id("").is_err());
    }

    #[test]
    fn query_encoding_keeps_the_query_language_readable() {
        assert_eq!(
            url_encode("assignee:me #Unresolved"),
            "assignee%3Ame%20%23Unresolved"
        );
        assert_eq!(url_encode("state: 1. Open"), "state%3A%201.%20Open");
    }

    #[test]
    fn an_empty_instance_url_falls_back_to_the_default() {
        let empty = settings("", "token");
        assert_eq!(instance_url(&empty), DEFAULT_URL);
        let trailing = settings("https://yt.example/", "");
        assert_eq!(instance_url(&trailing), "https://yt.example");
    }

    #[test]
    fn requests_carry_the_fields_the_renderers_read() {
        let settings = settings("https://yt.example/", "");
        assert_eq!(
            inbox_url(&settings),
            "https://yt.example/api/issues?query=assignee%3Ame%20%23Unresolved&fields=idReadable,summary,updated,project(shortName),customFields(name,value(name))&$top=100"
        );
        assert_eq!(
            search_url(&settings, "state: 2.2 Code Review"),
            "https://yt.example/api/issues?query=state%3A%202.2%20Code%20Review&fields=idReadable,summary,updated,project(shortName),customFields(name,value(name))&$top=50"
        );
        let url = issue_url(&settings, "WATI-123").unwrap();
        assert!(url.starts_with("https://yt.example/api/issues/WATI-123?fields="));
        assert!(url.contains("comments(text,author(fullName),created,deleted)"));
        assert!(issue_url(&settings, "../oops").is_err());
    }
}
