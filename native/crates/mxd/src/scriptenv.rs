//! The script / terminal / agent environment of a workspace (§2.8).

use std::collections::BTreeMap;

use mx_proto::Workspace;

use crate::shellenv::ShellEnv;

/// The `MULTIPLEX_*` variables of a workspace.
pub fn workspace_vars(ws: &Workspace, repo_path: &str) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("MULTIPLEX_WORKSPACE_NAME".to_owned(), ws.dir_name.clone()),
        ("MULTIPLEX_WORKSPACE_PATH".to_owned(), ws.path.clone()),
        ("MULTIPLEX_ROOT_PATH".to_owned(), repo_path.to_owned()),
        (
            "MULTIPLEX_DEFAULT_BRANCH".to_owned(),
            ws.target_branch.clone(),
        ),
        ("MULTIPLEX_PORT".to_owned(), ws.port_base.to_string()),
        ("MULTIPLEX_IS_LOCAL".to_owned(), "1".to_owned()),
    ])
}

/// The full environment of a script or terminal: the login-shell
/// environment minus `MULTIPLEX_INTERNAL_*`, plus the workspace variables and
/// `TERM=xterm-256color`.
pub fn script_env(shell: &ShellEnv, ws: &Workspace, repo_path: &str) -> Vec<(String, String)> {
    let mut env = shell.child_env();
    env.extend(workspace_vars(ws, repo_path));
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.into_iter().collect()
}

/// What a layered environment is for (§4.6 `layered_env`).
#[derive(Debug, Clone, Default)]
pub struct ScriptExtras {
    /// Set for agent sessions and their tools: `MULTIPLEX_SESSION_ID`.
    pub session_id: Option<String>,
}

/// The layered environment of scripts, PTYs, actions and agent sessions
/// (protocols §5.2 "Ports and env (M3)"): login shell → user env files →
/// user vars → repo env files → repo vars → minus repo `unset` →
/// `MULTIPLEX_*` (including `MULTIPLEX_WORKSPACE_ID`, `…_SHORT_ID`,
/// `MULTIPLEX_PORT_COUNT`, `MULTIPLEX_USER_ID` when signed in and, for
/// sessions, `MULTIPLEX_SESSION_ID`).
pub async fn layered_env(
    d: &crate::daemon::Daemon,
    ws: &Workspace,
    repo: &mx_proto::Repo,
    extra: &ScriptExtras,
) -> crate::error::ApiResult<BTreeMap<String, String>> {
    crate::m3::lifecycle::env::layered(d, ws, repo, extra.session_id.as_deref()).await
}
