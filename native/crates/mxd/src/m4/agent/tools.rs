//! The M4 tools of the built-in `multiplex` MCP server (protocols.md
//! §6.4.4, §6.4.5): the `Browser*` tools that drive the app's preview
//! (through panel's bridge) and `GetArtifactTemplate`, plus the
//! system-prompt paragraphs that name them.
//!
//! - Browser tools are offered when `allowAgentsUsePreviews` is on (and not
//!   forced off by the org), the daemon lists `browserBridge`, and an app
//!   can drive previews right now. Every call checks the setting again; in
//!   plan mode only the looking tools run.
//! - `GetArtifactTemplate` is offered when the active org has templates and
//!   `artifactsEnabled` is on.

use std::sync::Arc;

use mx_proto::m4::cloud::ArtifactTemplate;
use mx_proto::m4::panel::BrowserAction;
use mx_proto::sidecar::{MultiplexToolDef, ToolCallResult};
use mx_proto::{PermissionMode, Settings};
use serde_json::{Value, json};

use crate::daemon::Daemon;

pub const TEMPLATE_TOOL: &str = "GetArtifactTemplate";
/// The Codex harness's own call (never offered to an agent): `/personality
/// <name>` in a Codex chat saves `{personality}` for new Codex chats.
pub const PERSONALITY_TOOL: &str = "SetCodexPersonality";
pub const BROWSER_DISABLED: &str = "Multiplex doesn't let agents use the preview browser right now. The user can allow it in Settings › Agents (“Allow agents to use previews”).";
pub const BROWSER_PLAN_REFUSAL: &str = "Not allowed in plan mode: only BrowserTabs, BrowserSnapshot, BrowserScreenshot and BrowserConsole run while planning.";
/// At most this many templates are listed in the prompt.
const MAX_LISTED_TEMPLATES: usize = 30;

fn def(name: &str, description: &str, props: Value, required: &[&str]) -> MultiplexToolDef {
    MultiplexToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: json!({"type": "object", "properties": props, "required": required, "additionalProperties": false}),
    }
}

/// The `Browser*` tools, in a stable order.
pub fn browser_definitions() -> Vec<MultiplexToolDef> {
    let tab = json!({"type": "string", "description": "A preview tab id from BrowserTabs (default: the active one)."});
    let r#ref = json!({"type": "string", "description": "An element ref from the latest BrowserSnapshot of the same tab, like t3e12."});
    vec![
        def(
            "BrowserTabs",
            "Lists this workspace's preview tabs in Multiplex (id, URL, title, which one is active).",
            json!({}),
            &[],
        ),
        def(
            "BrowserOpen",
            "Opens a URL in a Multiplex preview tab (http or https only, for example your dev server on $MULTIPLEX_PORT) and waits for it to load.",
            json!({"url": {"type": "string"}, "newTab": {"type": "boolean", "description": "Open a new tab instead of reusing the active one."}}),
            &["url"],
        ),
        def(
            "BrowserNavigate",
            "Goes back, forward, reloads, or loads another URL in a preview tab.",
            json!({"tabId": tab, "to": {"type": "string", "description": "back, forward, reload, or a URL."}}),
            &["to"],
        ),
        def(
            "BrowserSnapshot",
            "Returns the page as an outline of its elements, one per line with a ref (like [ref=e3]) that BrowserClick, BrowserType and BrowserScroll use. Refs change after navigation or a new snapshot.",
            json!({"tabId": tab}),
            &[],
        ),
        def(
            "BrowserClick",
            "Clicks an element from the latest snapshot.",
            json!({"ref": r#ref}),
            &["ref"],
        ),
        def(
            "BrowserType",
            "Types text into a field from the latest snapshot.",
            json!({"ref": r#ref, "text": {"type": "string"}, "submit": {"type": "boolean", "description": "Press Enter afterwards."}, "clear": {"type": "boolean", "description": "Clear the field first."}}),
            &["ref", "text"],
        ),
        def(
            "BrowserPressKey",
            "Presses a key in the preview, like Enter, Tab, Escape, ArrowDown or Meta+a.",
            json!({"key": {"type": "string"}}),
            &["key"],
        ),
        def(
            "BrowserScroll",
            "Scrolls the page, or an element from the latest snapshot, by dy pixels (negative scrolls up).",
            json!({"ref": r#ref, "dy": {"type": "number"}}),
            &["dy"],
        ),
        def(
            "BrowserScreenshot",
            "Takes a PNG screenshot of a preview tab (the visible part, or the whole page).",
            json!({"tabId": tab, "fullPage": {"type": "boolean"}}),
            &[],
        ),
        def(
            "BrowserConsole",
            "Returns the preview's console messages and failed network requests (since the last call by default).",
            json!({"sinceLast": {"type": "boolean", "description": "Only what is new since the last call (default true)."}}),
            &[],
        ),
        def(
            "BrowserWaitFor",
            "Waits until text appears on the page (up to 15 s), or for a number of milliseconds (up to 10 s).",
            json!({"text": {"type": "string"}, "ms": {"type": "integer", "minimum": 0, "maximum": 10000}}),
            &[],
        ),
    ]
}

pub fn template_definition() -> MultiplexToolDef {
    def(
        TEMPLATE_TOOL,
        "Returns the HTML of one of your organization's artifact templates (ids are listed in your instructions). Start an HTML artifact from it when one fits.",
        json!({"id": {"type": "string"}}),
        &["id"],
    )
}

/// Whether agents may use the preview browser per the (managed) settings.
pub fn previews_allowed(d: &Daemon, settings: &Settings) -> bool {
    let forced_off =
        crate::m4::cloud::managed(d).is_some_and(|m| m.allow_agents_use_previews == Some(false));
    settings.m4.allow_agents_use_previews && !forced_off
}

/// Whether the browser tools are offered to a session starting now.
pub fn browser_offered(d: &Daemon, settings: &Settings) -> bool {
    previews_allowed(d, settings)
        && crate::m4::panel::features(d).contains(&"browserBridge")
        && crate::m4::panel::browser::available(d)
}

/// The org templates listed in the prompt (when artifacts are on).
pub fn templates_offered(d: &Daemon, settings: &Settings) -> Vec<ArtifactTemplate> {
    if !settings.m3.artifacts_enabled {
        return Vec::new();
    }
    crate::m4::cloud::org_templates(d)
}

/// The M4 tools and prompt paragraphs of a session starting now.
pub struct Extras {
    pub tools: Vec<MultiplexToolDef>,
    pub prompt: String,
}

pub fn session_extras(d: &Daemon, settings: &Settings) -> Extras {
    let mut tools = Vec::new();
    let mut prompt = String::new();
    if browser_offered(d, settings) {
        tools.extend(browser_definitions());
        prompt.push_str(&browser_paragraph());
    }
    let templates = templates_offered(d, settings);
    if !templates.is_empty() {
        tools.push(template_definition());
        prompt.push_str(&templates_paragraph(&templates));
    }
    Extras { tools, prompt }
}

pub fn browser_paragraph() -> String {
    "\n\nYou can use the Multiplex preview browser, which the user sees next to this chat: BrowserOpen loads a page (your dev server, say), BrowserSnapshot lists its elements with refs, BrowserClick, BrowserType, BrowserPressKey and BrowserScroll act on them, BrowserScreenshot shows you the page, BrowserConsole reads console errors and failed requests, BrowserWaitFor waits for text, and BrowserTabs and BrowserNavigate manage tabs. Use them to check UI work yourself before you report it done.".to_owned()
}

pub fn templates_paragraph(templates: &[ArtifactTemplate]) -> String {
    let mut s = String::from(
        "\n\nYour organization shares HTML artifact templates. When you make an HTML artifact and one of them fits, call GetArtifactTemplate with its id and build on that HTML:",
    );
    for t in templates.iter().take(MAX_LISTED_TEMPLATES) {
        let name = one_line(&t.name, 80);
        match t.description.as_deref().map(|d| one_line(d, 200)) {
            Some(desc) if !desc.is_empty() => {
                s.push_str(&format!("\n- {name} (id {}): {desc}", t.id))
            }
            _ => s.push_str(&format!("\n- {name} (id {})", t.id)),
        }
    }
    if templates.len() > MAX_LISTED_TEMPLATES {
        s.push_str(&format!(
            "\n- …and {} more.",
            templates.len() - MAX_LISTED_TEMPLATES
        ));
    }
    s
}

fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!("{}…", flat.chars().take(max - 1).collect::<String>())
    }
}

/// The gate of a `Browser*` call: `Some(refusal)` when it may not run.
pub fn browser_gate(
    d: &Daemon,
    settings: &Settings,
    action: &BrowserAction,
    mode: PermissionMode,
) -> Option<ToolCallResult> {
    if !previews_allowed(d, settings) {
        return Some(ToolCallResult::error(BROWSER_DISABLED));
    }
    if mode == PermissionMode::Plan && !action.is_read_only() {
        return Some(ToolCallResult::error(BROWSER_PLAN_REFUSAL));
    }
    None
}

/// `GetArtifactTemplate {id}`.
pub async fn get_template(d: &Arc<Daemon>, input: &Value) -> ToolCallResult {
    let settings = match d.settings().await {
        Ok(s) => s,
        Err(e) => return ToolCallResult::error(e.message().to_owned()),
    };
    if !settings.m3.artifacts_enabled {
        return ToolCallResult::error("Artifacts are turned off in Settings › Artifacts.");
    }
    let Some(id) = input
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return ToolCallResult::error("Pass the template's id.");
    };
    let templates = crate::m4::cloud::org_templates(d);
    let Some(t) = templates.iter().find(|t| t.id == id) else {
        return ToolCallResult::error(format!(
            "No template {id}. The ids are listed in your instructions."
        ));
    };
    match crate::m4::cloud::org_template_html(d, &t.id).await {
        Ok(html) => ToolCallResult::text(html),
        Err(e) => ToolCallResult::error(format!(
            "Couldn't get the template “{}”: {}",
            t.name,
            e.message()
        )),
    }
}

/// `SetCodexPersonality {personality}` from a Codex chat's sidecar.
pub async fn set_personality(d: &Arc<Daemon>, session_id: &str, input: &Value) -> ToolCallResult {
    use mx_store::Queries;
    let sid = session_id.to_owned();
    match d.store.read_async(move |r| r.get_session(&sid)).await {
        Ok(s) if s.agent == mx_proto::m4::AgentKind::Codex => {}
        Ok(_) => return ToolCallResult::error("Only Codex chats have a personality."),
        Err(e) => {
            return ToolCallResult::error(crate::error::ApiError::from(e).message().to_owned());
        }
    }
    let Some(p) = input
        .get("personality")
        .and_then(Value::as_str)
        .and_then(mx_proto::m4::agent::CodexPersonality::parse)
    else {
        return ToolCallResult::error("personality: one of none, friendly, pragmatic.");
    };
    match super::harness::set_personality(d, Some(p)).await {
        Ok(()) => ToolCallResult::text(format!(
            "New Codex chats use the {} personality.",
            p.as_str()
        )),
        Err(e) => ToolCallResult::error(e.message().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_tools_match_the_bridge_actions() {
        let defs = browser_definitions();
        assert_eq!(defs.len(), 11);
        for t in &defs {
            assert!(
                BrowserAction::from_tool_name(&t.name).is_some(),
                "{} has no bridge action",
                t.name
            );
            assert_eq!(t.input_schema["type"], "object");
        }
        let read_only: Vec<&str> = defs
            .iter()
            .filter(|t| {
                BrowserAction::from_tool_name(&t.name)
                    .unwrap()
                    .is_read_only()
            })
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(
            read_only,
            vec![
                "BrowserTabs",
                "BrowserSnapshot",
                "BrowserScreenshot",
                "BrowserConsole"
            ]
        );
    }

    #[test]
    fn template_paragraph_lists_names_ids_and_descriptions() {
        let t = |id: &str, name: &str, desc: Option<&str>| ArtifactTemplate {
            id: id.into(),
            org_id: "o".into(),
            name: name.into(),
            description: desc.map(Into::into),
            updated_at: 0,
        };
        let p = templates_paragraph(&[
            t("t1", "Status report", Some("Weekly\nstatus  page")),
            t("t2", "Diagram", None),
        ]);
        assert!(p.contains("GetArtifactTemplate"));
        assert!(p.contains("- Status report (id t1): Weekly status page"));
        assert!(p.contains("- Diagram (id t2)"));
        let many: Vec<ArtifactTemplate> = (0..35).map(|i| t(&format!("t{i}"), "x", None)).collect();
        assert!(templates_paragraph(&many).contains("…and 5 more."));
    }
}
