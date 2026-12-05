//! M4 panel wire types (protocols.md §6.4.4): the agent browser bridge.
//! Owner: panel.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// A browser action the daemon asks the app to run (§6.4.4).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BrowserAction {
    Tabs,
    Open,
    Navigate,
    Snapshot,
    Click,
    Type,
    Press,
    Scroll,
    Screenshot,
    Console,
    Wait,
    /// A value from a newer daemon (kept verbatim).
    Other(String),
}

impl BrowserAction {
    pub const ALL: [BrowserAction; 11] = [
        BrowserAction::Tabs,
        BrowserAction::Open,
        BrowserAction::Navigate,
        BrowserAction::Snapshot,
        BrowserAction::Click,
        BrowserAction::Type,
        BrowserAction::Press,
        BrowserAction::Scroll,
        BrowserAction::Screenshot,
        BrowserAction::Console,
        BrowserAction::Wait,
    ];

    pub fn as_str(&self) -> &str {
        match self {
            BrowserAction::Tabs => "tabs",
            BrowserAction::Open => "open",
            BrowserAction::Navigate => "navigate",
            BrowserAction::Snapshot => "snapshot",
            BrowserAction::Click => "click",
            BrowserAction::Type => "type",
            BrowserAction::Press => "press",
            BrowserAction::Scroll => "scroll",
            BrowserAction::Screenshot => "screenshot",
            BrowserAction::Console => "console",
            BrowserAction::Wait => "wait",
            BrowserAction::Other(s) => s,
        }
    }

    pub fn parse(s: &str) -> BrowserAction {
        Self::ALL
            .into_iter()
            .find(|a| a.as_str() == s)
            .unwrap_or_else(|| BrowserAction::Other(s.to_owned()))
    }

    /// The agent tool name for this action (§6.4.4), e.g. `BrowserClick`.
    pub fn tool_name(&self) -> Option<&'static str> {
        Some(match self {
            BrowserAction::Tabs => "BrowserTabs",
            BrowserAction::Open => "BrowserOpen",
            BrowserAction::Navigate => "BrowserNavigate",
            BrowserAction::Snapshot => "BrowserSnapshot",
            BrowserAction::Click => "BrowserClick",
            BrowserAction::Type => "BrowserType",
            BrowserAction::Press => "BrowserPressKey",
            BrowserAction::Scroll => "BrowserScroll",
            BrowserAction::Screenshot => "BrowserScreenshot",
            BrowserAction::Console => "BrowserConsole",
            BrowserAction::Wait => "BrowserWaitFor",
            BrowserAction::Other(_) => return None,
        })
    }

    /// The action behind an agent tool name (`BrowserClick` → `click`).
    pub fn from_tool_name(name: &str) -> Option<BrowserAction> {
        Self::ALL.into_iter().find(|a| a.tool_name() == Some(name))
    }

    /// Actions that only read (allowed in plan mode).
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            BrowserAction::Tabs
                | BrowserAction::Snapshot
                | BrowserAction::Screenshot
                | BrowserAction::Console
        )
    }
}

impl fmt::Display for BrowserAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for BrowserAction {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for BrowserAction {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Ok(BrowserAction::parse(&s))
    }
}

/// Every agent tool name of the browser bridge.
pub const BROWSER_TOOL_NAMES: &[&str] = &[
    "BrowserTabs",
    "BrowserOpen",
    "BrowserNavigate",
    "BrowserSnapshot",
    "BrowserClick",
    "BrowserType",
    "BrowserPressKey",
    "BrowserScroll",
    "BrowserScreenshot",
    "BrowserConsole",
    "BrowserWaitFor",
];

/// Daemon → app (`{topic: "browser", type: "call", call}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserCall {
    pub call_id: String,
    pub workspace_id: String,
    pub session_id: String,
    pub action: BrowserAction,
    /// Per action (§6.4.4).
    #[serde(default)]
    pub params: Value,
    /// ms epoch; the app drops late calls.
    pub deadline: i64,
}

/// A browser error (`kind` per §6.4.4: noApp, noTab, staleRef, timeout,
/// scheme, disabled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserError {
    pub kind: String,
    pub message: String,
}

/// `browser.respond` params (app → daemon).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRespondParams {
    pub call_id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_b64: Option<String>,
    /// `"image/png" | "image/jpeg"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<BrowserError>,
}

/// Error kinds of the browser bridge.
pub mod error_kinds {
    pub const NO_APP: &str = "noApp";
    pub const NO_TAB: &str = "noTab";
    pub const STALE_REF: &str = "staleRef";
    pub const TIMEOUT: &str = "timeout";
    pub const SCHEME: &str = "scheme";
    pub const DISABLED: &str = "disabled";
}

/// The pseudo workspace id that owns the agent-login PTY (L8).
pub const AGENT_LOGIN_PTY_OWNER: &str = "multiplex-agent-login";

pub const METHODS: &[&str] = &["browser.respond"];

pub mod methods {
    use super::*;
    use crate::rpc::{Empty, rpc_method};

    rpc_method!(
        BrowserRespond,
        "browser.respond",
        BrowserRespondParams,
        Empty
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_map_to_tools_and_back() {
        for a in BrowserAction::ALL {
            let tool = a.tool_name().unwrap();
            assert!(BROWSER_TOOL_NAMES.contains(&tool));
            assert_eq!(BrowserAction::from_tool_name(tool), Some(a.clone()));
            assert_eq!(BrowserAction::parse(a.as_str()), a);
        }
        assert_eq!(
            BrowserAction::parse("drag"),
            BrowserAction::Other("drag".into())
        );
    }
}
