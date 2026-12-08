# Feature parity

This page tracks every feature Multiplex means to have and where each one stands in this fork of bb. A feature is "done (bb)" when upstream bb already provides it, "done (Multiplex)" when one of the bundled `mx-*` plugins or a fork change provides it, "partial" when the core of it exists but pieces are missing, "planned" when a Multiplex plugin will add it, "needs core change" when it needs a change to the app, server or plugin SDK first, "waiting on hosted service" when it depends on api.multiplex.build or other hosted pieces that are not live yet, and "not planned" when it was dropped.

Multiplex plugins: `mx-checkpoints` (per-turn file snapshots, rollback, fork from a turn), `mx-review` (PR bar, checks, review comments, AI review, git actions), `mx-stacks` (stacked pull requests), `mx-files` (content search, file tree, artifacts tab), `mx-linear` (Linear issues), `mx-team` (organizations, presence, sharing, inbox, managed settings), `mx-cloud` (publishing, sync, hosted workspaces, relay pairing), `mx-loadouts` (model loadouts and snippets), `mx-agent-tools` (agent tools and MCP management). `mx-workspace`, `mx-theme`, `mx-checkpoints`, `mx-files` and `mx-linear` ship as bundled plugins; the first two will grow.

Summary:

| status | features |
|---|---|
| done (bb) | 172 |
| done (Multiplex) | 29 |
| partial | 179 |
| planned | 126 |
| needs core change | 40 |
| waiting on hosted service | 26 |
| not planned | 10 |
| total | 582 |

The test column names one existing test that exercises a finished feature; "not cited yet" means the mapping pass did not record one, not that none exists.

Some features appear in more than one table (for example once as a feature and once as a shortcut); they are listed where a reader would look for them.

## Projects and workspaces

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.1-01 | Add a local folder as a project. | partial | core: apps/app + mx-workspace; Add project from a plugin done (G30, upstream.md 8r) | - |
| 3.1-02 | Clone a repository from a URL into a new project. | partial | core: apps/server routes/projects.ts, server-contract + mx-workspace UI | - |
| 3.1-03 | Search the user's GitHub repositories inside the clone dialog. | planned | mx-workspace | - |
| 3.1-04 | Start a project from scratch: make a folder, set up git, optionally publish it as a private GitHub repository, and open the first workspace. | planned | mx-workspace | - |
| 3.1-05 | Project menu in the create composer with icons, order, open folder and clone. | partial | mx-workspace | - |
| 3.1-06 | Remove a project and clean up its workspaces. | done (bb) | apps/app + apps/server | apps/server/test/public/public-thread-storage-deletion-repeats.test.ts |
| 3.1-07 | Give a project its own display name. | done (bb) | apps/app + apps/server | not cited yet |
| 3.1-08 | Project icon from the repo favicon, an upload, or a symbol. | planned | mx-workspace | - |
| 3.1-09 | Hide projects and reorder them in the sidebar. | partial | mx-workspace | - |
| 3.1-10 | Detect each repo's default branch for new workspaces. | done (bb) | plugins/environment-git-worktree | plugins/environment-git-worktree/host/base-branch.test.ts |
| 3.1-11 | Choose which git remote a project uses for bases and pushes. | partial | core: plugins/environment-git-worktree | - |
| 3.1-12 | Branch prefix: none, GitHub username, or custom; per repo with a user default. | partial | core: apps/server thread-create-helpers, apps/app SettingsView | - |
| 3.1-13 | Delete the workspace branch when it is archived. | done (bb) | plugins/environment-git-worktree | plugins/environment-git-worktree/host.test.ts |
| 3.1-14 | Archive workspaces automatically once their pull request merges. | planned | mx-review | - |
| 3.1-15 | First plain push of a workspace branch sets its upstream. | needs core change | core: plugins/environment-git-worktree | - |
| 3.1-16 | Per-repo setup script run when a workspace is created. | done (bb) | core + mx-workspace | apps/server/test/services/environments/project-environment-hooks.test.ts |
| 3.1-17 | Per-repo script run before a workspace is archived; failures reported. | partial | core: apps/server environment retirement | - |
| 3.1-18 | Run button for the workspace's run command. | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/scripts/run.test.ts |
| 3.1-19 | Copy untracked files into new workspaces, with preview and count. | partial | mx-workspace | - |
| 3.1-20 | User and project environment variables, secrets encrypted, .env import, layering. | partial | core: apps/server machines env, apps/app settings | - |
| 3.1-21 | Named preview URLs per repo with an open menu. | partial | mx-workspace | - |
| 3.1-22 | Repo-committed settings file picked up by the app. | partial | mx-workspace | - |
| 3.1-23 | Per-project settings pages: General, Git, Environment, Scripts, Actions. | partial | mx-workspace; project-scoped plugin settings and project page sections done (G4, upstream.md 8o) | - |
| 3.1-24 | Choose and move the folder where workspaces live. | needs core change | core: plugins/environment-git-worktree | - |
| 3.1-25 | Start a new workspace from a prompt with attachments and model choice. | done (Multiplex) | mx-workspace + apps/app composer | plugins/mx-workspace/app/navigation/navigation.test.tsx |
| 3.1-26 | Pick the base branch a new workspace starts from. | done (bb) | plugins/environment-git-worktree | plugins/environment-git-worktree/app.test.tsx |
| 3.1-27 | Start a workspace on an existing local or remote branch. | partial | core: plugins/environment-git-worktree + mx-workspace UI | - |
| 3.1-28 | Start a workspace on a pull request's branch, including forks. | partial | core: plugins/environment-git-worktree + mx-workspace | - |
| 3.1-29 | Start a workspace from a GitHub or Linear issue with its context. | partial | mx-linear (issue list and start workspace); source chooser in mx-workspace | - |
| 3.1-30 | Fork a conversation into a new workspace at a chosen turn's code state. | done (Multiplex) | mx-checkpoints | plugins/mx-checkpoints/server.test.ts |
| 3.1-31 | Fetch the remote before creating a workspace, falling back when offline. | done (bb) | plugins/environment-git-worktree | plugins/environment-git-worktree/host/base-branch.test.ts |
| 3.1-32 | Give new workspaces memorable place names, avoiding repeats. | needs core change | core: apps/server thread-create-helpers + mx-workspace | - |
| 3.1-33 | Name the branch from the first message automatically; rename by hand. | partial | core: apps/server, plugins/environment-git-worktree | - |
| 3.1-34 | Rename a workspace. | done (bb) | apps/app + mx-workspace | apps/app/src/components/dialogs/RenameDialog.test.tsx |
| 3.1-35 | Short sequential workspace ids shown as W-N. | planned | mx-workspace | - |
| 3.1-36 | Per-workspace port range exposed to scripts and agents. | partial | mx-workspace | - |
| 3.1-37 | Workspace, thread and project ids in the shell environment. | done (bb) | packages/agent-runtime | not cited yet |
| 3.1-38 | Private per-workspace scratch folder outside git. | done (bb) | apps/server | apps/server/test/public/public-thread-storage-deletion-repeats.test.ts |
| 3.1-39 | Reliable create/ready/failed/archived states with retries. | done (bb) | apps/server | apps/server/test/environments/environment-lifecycle-orderings.test.ts |
| 3.1-40 | Card at the top of a new chat describing the workspace and setup status. | partial | mx-workspace | - |
| 3.1-41 | Setup failure leaves the workspace usable and offers an agent fix. | needs core change | core: apps/server environment engine + mx-workspace | - |
| 3.1-42 | Stop and rerun setup with recorded state. | partial | core: environment engine + plugin SDK environments + mx-workspace | - |
| 3.1-43 | View, copy and attach setup logs. | partial | mx-workspace | - |
| 3.1-44 | Retry a workspace whose creation failed. | done (bb) | apps/server | apps/server/test/threads/thread-provisioning-recovery.test.ts |
| 3.1-45 | Archive a workspace safely, stopping its processes and removing the worktree. | partial | core: plugins/environment-git-worktree | - |
| 3.1-46 | Keep a workspace's plans and attachments through archive and restore. | done (bb) | apps/server | not cited yet |
| 3.1-47 | Archive or restore several workspaces at once. | partial | mx-workspace | - |
| 3.1-48 | Restore an archived workspace on its original branch. | done (bb) | apps/server + plugins/environment-git-worktree | apps/server/test/threads/thread-environment-restore.test.ts |
| 3.1-49 | Restore an archived workspace onto a new branch when the old one moved or is in use. | needs core change | core: plugins/environment-git-worktree | - |
| 3.1-50 | List archived workspaces. | done (bb) | apps/app | not cited yet |
| 3.1-51 | Delete a workspace permanently. | done (bb) | apps/app + apps/server | apps/server/test/threads/thread-purge.test.ts |
| 3.1-52 | Try a workspace's changes live in the main checkout, then revert. | done (Multiplex) | mx-checkpoints (Checkpoints tab) | plugins/mx-checkpoints/spotlight.test.ts |
| 3.1-53 | Terminal opened in the project's root checkout. | planned | mx-workspace | - |
| 3.1-54 | Workspaces spanning several repositories on one branch. | done (bb) | plugins/environment-git-worktree + apps/server | apps/server/test/public/public-project-source-folders.test.ts |
| 3.1-55 | Change the branch a workspace merges into. | done (bb) | plugins/git | plugins/git/server.test.ts |
| 3.1-56 | Right-click menu for a workspace row. | done (Multiplex) | mx-workspace + apps/app | apps/app/src/components/thread/ThreadActionsMenu.test.tsx |
| 3.1-57 | Copy and open app links to a workspace. | partial | core: apps/desktop | - |
| 3.1-58 | Keyboard shortcuts for new workspace, source picker, add repo, archive, repo settings. | partial | mx-workspace | - |
| 3.1-59 | Agents can create and manage workspaces locally. | done (bb) | apps/cli + plugins | not cited yet |
| 3.1-60 | Sync workspace metadata (sections, PR summary, status) to the cloud. | planned | mx-cloud | - |
| 3.1-61 | Workspaces running on cloud machines. | waiting on hosted service | hosted service (pending); mx-cloud | - |
| 3.1-62 | Scan disk use and clean up old workspaces. | done (bb) | plugins/storage-retention | not cited yet |
| 3.1-63 | Readable folder alias for each workspace that follows renames. | planned | mx-workspace | - |
| 3.1-64 | Setup panel tab with live output and an 'add setup script' card. | partial | mx-workspace | - |
| 3.1-65 | Floating run/rerun/stop setup control. | partial | core: plugin SDK + mx-workspace | - |
| 3.1-66 | Shared lists of GitHub pull requests and issues for pickers. | done (bb) | plugins/github | plugins/github/server.rpc.test.ts |

## Panels, terminals, files and preview

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.2-1 | Lower process panel in the workspace column: resizable split, collapse chevron, Mod+J, layout remembered per workspace | partial | mx-workspace | - |
| 3.2-2 | Setup tab showing live and finished output of the workspace setup script | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/inspector/setup.test.ts |
| 3.2-3 | Run, rerun and stop the setup script from the Setup tab | partial | mx-workspace | - |
| 3.2-4 | Card offering to have the agent write a setup script or add one by hand | planned | mx-workspace | - |
| 3.2-5 | Archive script failure toast with log link; layered environment variables for scripts | partial | mx-workspace | - |
| 3.2-6 | Several named run actions per repository, with a default one | planned | mx-workspace | - |
| 3.2-7 | Run tab with start/stop split button, task menu, run shortcut and idle state | partial | mx-workspace | - |
| 3.2-8 | Empty Run state with an Add action dialog | planned | mx-workspace | - |
| 3.2-9 | Starting a run stops the same repo's runs in other workspaces | partial | mx-workspace | - |
| 3.2-10 | Run waits for an in-progress setup to finish before starting | planned | mx-workspace | - |
| 3.2-11 | Per-workspace port list and an assigned base port | partial | mx-workspace | - |
| 3.2-12 | Header button opening the workspace's local URL, with a URL menu and Mod+Shift+B | planned | mx-workspace | - |
| 3.2-13 | Detect dev-server URLs, listening ports and launched GUI apps from runs | partial | mx-workspace | - |
| 3.2-14 | Numbered terminal tabs with program name, status icons, cap and focused-terminal tab keys | partial | core: apps/app, apps/server keybindings | - |
| 3.2-15 | Mac editing keys inside terminals: clear, kill line, line/word jumps, soft newline | needs core change | core: apps/app terminal | - |
| 3.2-16 | Terminals survive a daemon restart, shown read-only as restored | partial | core: apps/host-daemon, apps/server | - |
| 3.2-17 | User settings for terminal font family, size and scrollback | partial | core: apps/app | - |
| 3.2-18 | Large terminal tab in the main area with launch presets | partial | mx-workspace | - |
| 3.2-19 | Agents can read terminal output | done (bb) | bb core | apps/cli/src/__tests__/command-output/terminal.test.ts |
| 3.2-20 | Terminals and ports for cloud workspaces | waiting on hosted service | hosted service (pending); mx-cloud | - |
| 3.2-21 | In-app web preview tab with URL bar, navigation, server picker, devtools and screenshots | partial | core: apps/desktop + mx-workspace | - |
| 3.2-22 | Annotate elements on a previewed page and send notes to the agent | done (bb) | plugins/agent-annotations | plugins/agent-annotations/annotations.test.ts |
| 3.2-23 | Agents can drive and screenshot the in-app preview browser | done (bb) | plugins/browser-automation | plugins/browser-automation/host.test.ts |
| 3.2-24 | Grid of workspace artifacts with summary cards, import by drop and archived view | partial | mx-files (grid, import, archived view; no summary cards yet) | - |
| 3.2-25 | Render HTML artifacts locally in a sandbox, also inside the transcript | done (bb) | bb core + plugins/inline-vis | apps/app/src/components/secondary-panel/ThreadSecondaryPanelTabContent.html-routing.test.tsx |
| 3.2-26 | Shared artifact templates for a team | planned | mx-cloud | - |
| 3.2-27 | Browsable file tree of the workspace with live updates and a context menu | partial | mx-files (tree, live updates, menu; no discard item or read marks yet) | - |
| 3.2-28 | Filter fields for the file tree and changed-file lists | done (bb) | plugins/git, plugins/monaco-editor | plugins/git/ui/diff/diff-file-filters.test.ts |
| 3.2-29 | Fuzzy file open, with a modifier to open a changed file's diff | partial | core: apps/app | - |
| 3.2-30 | Content search across the workspace with options, opening results at the line | done (Multiplex) | mx-files | plugins/mx-files/host/search.test.ts |
| 3.2-31 | Open a file in a tab, edit it, save with disk-conflict handling | done (bb) | plugins/monaco-editor | plugins/monaco-editor/app.test.tsx |
| 3.2-32 | Open the workspace in an external terminal app | done (bb) | bb core | packages/local-open-targets/test/workspace-open-targets.test.ts |
| 3.2-33 | Send a terminal, file or diff selection to the composer, by button or shortcut | partial | core: apps/app, apps/server keybindings | - |
| 3.2-34 | Shell prompt/command marks for program labels and per-command exit status | needs core change | core: apps/host-daemon, apps/app | - |
| 3.2-35 | Default choice of rendered or source view for Markdown files | partial | core: apps/app | - |
| 7.2-1 | Per-repository preview URLs used by the localhost button and preview picker | planned | mx-workspace | - |
| 7.2-2 | Open a terminal in the repository root, not a worktree | done (bb) | bb core | not cited yet |
| 7.2-3 | A command that runs the workspace's default run action | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/scripts/run.test.ts |
| 7.2-4 | Setting to show or hide the Artifacts tab | done (Multiplex) | mx-files | plugins/mx-files/app.test.tsx |
| 7.2-5 | Sync a workspace's changes into the repository root while it runs, then restore | done (Multiplex) | mx-checkpoints (Checkpoints tab) | plugins/mx-checkpoints/spotlight.test.ts |
| 7.2-6 | CPU and memory used by each workspace's processes | planned | mx-workspace | - |
| 7.2-7 | Repository settings page for actions, run mode, spotlight toggle and preview URLs | planned | mx-workspace; project-scoped plugin settings done (G4) | - |
| 7.2-8 | Per-repository prompts for general, review, PR creation, fixing errors, conflicts and branch naming | partial | mx-review | - |

## Chats, composer and transcript

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.3-01 | Several chats per workspace as tabs: new, close, reopen, cycle, rename, close others, copy link/transcript. | partial | mx-workspace | - |
| 3.3-02 | Built-in slash commands: review, clear, restart agent, add directory, MCP status, compact, plan. | partial | mx-agent-tools | - |
| 3.3-03 | @ menu also offers folders, a terminal's output as an attachment, and add-directory. | partial | mx-workspace | - |
| 3.3-04 | Optional setting that hides a stock agreeable opening phrase in agent replies (display only). | needs core change | core: apps/app | - |
| 3.3-05 | Experimental short animation on the composer when sending, disabled under reduced motion. | needs core change | core: plugins/composer | - |
| 3.3-06 | Chats get short generated titles after the first message, with regenerate. | done (bb) | apps/server | apps/server/test/threads/title-generation.test.ts |
| 3.3-07 | History popover listing every chat in the workspace, open or closed, to reopen one. | partial | mx-workspace | - |
| 3.3-08 | Show two chats side by side in split panes. | done (bb) | apps/app | apps/app/src/components/sidebar/paneContentSplitIndicator.render.test.tsx |
| 3.3-09 | Empty-chat composer placeholder text and a hint for the focus-composer shortcut. | partial | core: plugins/composer | - |
| 3.3-10 | Four starter prompt chips above an empty composer. | planned | mx-workspace | - |
| 3.3-11 | Shortcut quotes the selected transcript text into the composer, else focuses it. | partial | mx-workspace | - |
| 3.3-12 | Model picker with provider icons, favorites/loadouts, add/edit models, fast toggle, effort cycling. | partial | mx-loadouts | - |
| 3.3-13 | Five saved model+effort+speed slots, switchable by shortcut, shareable by link. | planned | mx-loadouts | - |
| 3.3-14 | Fast output mode toggle for models that support it. | done (bb) | plugins/provider-claude-code | not cited yet |
| 3.3-15 | The composer's plus menu: attach an issue, connect other workspaces, toggle plan mode, add a file, or insert a saved snippet. | partial | mx-linear (Link issue item) + mx-loadouts | - |
| 3.3-16 | Popover showing each MCP server's connection status for the chat's agent. | needs core change | core: plugins/provider-claude-code + mx-agent-tools | - |
| 3.3-17 | Strip above composer: context used, session cost/tokens, 5h/7d limits, auth state. | partial | mx-workspace | - |
| 3.3-18 | On a usage limit, wait and auto-resume at reset, with send-now/cancel controls. | done (bb) | plugins/provider-retry, plugins/account-pool | plugins/provider-retry/server.test.ts |
| 3.3-19 | Footer under each turn with the files it changed, a details hover, and buttons to copy the last reply, fork, or reset. | partial | mx-checkpoints (footer on the turn's last top-level reply, found within the G26 turn range in pages of 100 events; file list on hover; restore) + bb copy and fork; model and token details in the hover still to do | plugins/mx-checkpoints/server.test.ts |
| 3.3-20 | Collapse a turn's tool work into one counted row with failures; setting to never collapse. | partial | core: packages/thread-view | - |
| 3.3-21 | Readable rows for each tool call with details. | done (bb) | packages/thread-view, apps/app | packages/thread-view/test/tool-call-parsing.test.ts |
| 3.3-22 | Agent reasoning shown as collapsible rows with duration. | done (bb) | apps/app | apps/app/src/components/thread/timeline/TimelineReasoning.test.tsx |
| 3.3-23 | Agent todo list shown live in the chat. | done (bb) | apps/app | packages/thread-view/test/todo-snapshot-extraction.test.ts |
| 3.3-24 | Subagent work rows, plus a subagent badge on permission requests they raise. | partial | core: apps/app + packages/domain | - |
| 3.3-25 | List running background tasks per chat, stop them, show waiting state. | done (bb) | apps/app, packages/agent-runtime | apps/app/src/components/promptbox/banner/ThreadBackgroundCommandsCard.test.tsx |
| 3.3-26 | Roll a chat back to an earlier turn, optionally restoring files too. | done (Multiplex) | mx-checkpoints (offered only when the chat's agent can fork from that turn; a failed fork puts the files back) | plugins/mx-checkpoints/server.test.ts |
| 3.3-27 | Fork the conversation at a turn into a new chat tab or a new workspace. | done (Multiplex) | apps/app + mx-workspace | apps/server/test/services/threads/thread-fork-history.test.ts |
| 3.3-28 | Copy a message; concise or full copy of the whole chat. | partial | mx-workspace | - |
| 3.3-29 | Search chats and find text within the open transcript. | done (bb) | apps/app | packages/db/test/data/thread-search.test.ts |
| 3.3-30 | Send a message into a running turn to steer it. | done (bb) | apps/app, apps/server | apps/server/test/providers/bb-harness-steer-restart.test.ts |
| 3.3-31 | Setting for which key sends: Enter or Cmd+Enter, with newline on the other. | needs core change | core: plugins/composer | - |
| 3.3-32 | Queued messages: reorder, pause the queue, edit then steer. | partial | core: apps/app + apps/server | - |
| 3.3-33 | Up arrow recalls earlier prompts in the composer. | done (bb) | apps/app | apps/app/src/hooks/usePromptHistoryEnabled.test.tsx |
| 3.3-34 | Attach files/images; long pastes become files (toggle); paste copied files as paths. | partial | core: plugins/composer | - |
| 3.3-35 | @-mention files in the composer. | done (bb) | apps/app | apps/app/src/hooks/pathMentionSuggestions.test.ts |
| 3.3-36 | # picker for pull requests and issues from the code host and the issue tracker. | partial | mx-linear (Linear issues); code-host pull requests and issues open | - |
| 3.3-37 | Give a chat read access to other workspaces or folders as extra directories. | partial | mx-workspace | - |
| 3.3-38 | / menu of agent commands and skills. | done (bb) | apps/app | apps/app/src/hooks/useCommandSuggestions.test.ts |
| 3.3-39 | Saved text snippets inserted by picker or keyword autocomplete. | partial | mx-loadouts | - |
| 3.3-40 | Plan mode with hand-off to a new implementing chat, approve shortcut, queue-aware plan rules. | partial | core: apps/app + apps/server | - |
| 3.3-41 | Permission request cards to allow or deny agent actions. | done (bb) | apps/app | apps/app/src/components/thread/pending-interactions/ThreadPendingInteractionBanner.test.tsx |
| 3.3-42 | Per-chat permission modes including an automatic-review mode. | done (bb) | packages/domain, apps/app | apps/app/src/components/pickers/PermissionModePicker.test.tsx |
| 3.3-43 | Agent question cards, arrow keys move between questions. | done (bb) | apps/app, plugins/ask-user-question | apps/app/src/components/thread/user-questions/QuestionForm.test.tsx |
| 3.3-44 | Context compaction shown as a row with status and summary. | done (bb) | packages/thread-view | packages/thread-view/test/summary-event-compaction.test.ts |
| 3.3-45 | Rows for API retries, model changes, errors, plus continue-in-new-chat on failure. | done (bb) | packages/thread-view, plugins/provider-retry | apps/app/src/components/promptbox/banner/ThreadModelFallbackCard.test.tsx |
| 3.3-46 | System notifications for finished turns, questions and permission requests. | done (bb) | plugins/push-notifications | plugins/push-notifications/server.test.ts |
| 3.3-47 | Play a chosen or user-added sound when a turn completes. | planned | mx-workspace | - |
| 3.3-48 | Notifications about teammates' activity. | planned | mx-team | - |
| 3.3-49 | Keep the computer awake while agents work. | done (bb) | plugins/keep-awake | plugins/keep-awake/server.test.ts |
| 3.3-50 | Dictate into the composer with a shortcut. | partial | core: apps/app | - |
| 3.3-51 | User and repository instructions added to every agent chat. | done (bb) | plugins/custom-instructions | not cited yet |
| 3.3-52 | Choose among several agent harnesses per chat. | done (bb) | plugins/provider-* | apps/server/test/providers/provider-registry.test.ts |
| 3.3-53 | Provider-specific goal mode that keeps the agent working toward a stated goal. | done (bb) | plugins/provider-codex, packages/agent-runtime | not cited yet |
| 3.3-54 | Inline workspace images and video, and embedded HTML artifacts in replies. | done (bb) | apps/app, plugins/inline-vis | apps/app/src/components/ui/markdown-file-routing.test.tsx |
| 3.3-55 | Sticky scroll to bottom, jump-to-latest, lazy loading of older rows. | done (bb) | apps/app | apps/app/src/components/thread/timeline/useAutoLoadOlderRows.test.tsx |
| 3.3-56 | The chat keyboard shortcut set from the parity catalog as defaults. | partial | mx-workspace | - |
| 3.3-57 | Chat with an agent running in a cloud workspace from any device. | waiting on hosted service | hosted service (pending); mx-cloud | - |
| 7.3-x1 | Several chats run turns at the same time in one worktree. | done (bb) | packages/agent-runtime | packages/agent-runtime/src/runtime.multi-thread.test.ts |
| 7.3-x2 | Mark where an app-initiated message came from, such as review or fix-errors. | partial | mx-review | - |
| 7.4-x1 | One broken transcript row shows an error instead of blanking the chat. | done (bb) | apps/app | apps/app/src/components/thread/timeline/ThreadTimelineRows.row-isolation.test.tsx |
| 7.4-x2 | Transcript look: right-aligned user bubbles, plain assistant prose, flat code blocks, accented cards. | partial | mx-theme | - |

## Git, GitHub and review

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.4-1 | One PR status bar per workspace with a derived state and a single primary action | partial | mx-review | - |
| 3.4-2 | Inspector tabs: artifacts, all files, changes with live count, checks | partial | mx-workspace inspector + mx-files tabs (Search, All files, Artifacts) | - |
| 3.4-3 | Changed-files list with status marks, discard and open-in-editor actions | partial | mx-review | - |
| 3.4-4 | Diff scopes: uncommitted, branch, all, single commit, plus a shortcut for uncommitted | partial | mx-review; Git Diff tab scope target done (G2, upstream.md 8m) | - |
| 3.4-5 | Diff base follows the open PR's base branch | partial | mx-review | - |
| 3.4-6 | Diff viewer options: ignore whitespace, wrap, expand context, refresh on change | done (bb) | plugins/git | plugins/git/ui/diff/DiffFileCard.contextExpansion.test.tsx |
| 3.4-7 | Mark files viewed in the diff | done (bb) | plugins/git | plugins/git/server.test.ts |
| 3.4-8 | Line comments on the diff, stored per workspace, with next/previous navigation | planned | mx-review; core annotation slot done (G1, upstream.md 8l) | - |
| 3.4-9 | AI review of the workspace diff in a new chat that leaves line comments | partial | mx-review; core annotation slot done (G1) | - |
| 3.4-10 | Agent tools to read the workspace diff, leave/read diff comments, link a PR, set target branch | partial | mx-agent-tools | - |
| 3.4-11 | Discard changes to selected files after a confirm | planned | mx-review | - |
| 3.4-12 | Commit and push: agent-driven one-key action, manual commit kept | partial | mx-review | - |
| 3.4-13 | Push the branch, setting upstream, with HTTPS token fallback | partial | mx-review | - |
| 3.4-14 | Pull or sync the branch from its target (one key) | planned | mx-review | - |
| 3.4-15 | Detect merge conflicts with the target and offer an agent resolve action | partial | mx-review | - |
| 3.4-16 | Create a PR: agent-driven by default, manual title/body/draft form as fallback | planned | mx-review | - |
| 3.4-17 | Mark a draft PR ready for review | done (bb) | plugins/github-pr-status | plugins/github-pr-status/ui/PullRequestContextSegment.test.tsx |
| 3.4-18 | Merge the PR in one click with a default method, other methods in a menu | done (bb) | plugins/github-pr-status | plugins/github-pr-status/ui/PullRequestContextSegment.test.tsx |
| 3.4-19 | Enable auto-merge and show merge-queue states | partial | mx-review | - |
| 3.4-20 | Archive the workspace automatically once its PR merges | planned | mx-review | - |
| 3.4-21 | Checks list: required vs optional, state, duration, links, deployments | partial | mx-review; full check list from plugins/github-pr-status done (G3, upstream.md 8n) | - |
| 3.4-22 | View a failing check's log in a sheet with copy | planned | mx-review | - |
| 3.4-23 | Re-run failed checks | planned | mx-review | - |
| 3.4-24 | Fix errors: send failing-check logs to the agent with a fix prompt | planned | mx-review | - |
| 3.4-25 | Sync GitHub review threads: show inline, resolve, hide, add all to chat | partial | mx-review; core annotation slot done (G1) | - |
| 3.4-26 | Reviewers list, request a review, approve the PR | partial | mx-review | - |
| 3.4-27 | PR status polling with ref-change refresh and rate-limit backoff | done (bb) | plugins/github-pr-status + plugins/git | plugins/github-pr-status/store.test.ts |
| 3.4-28 | Manually link or unlink a PR to a workspace | planned | mx-review dialog; link/unlink RPC in plugins/github-pr-status done (G3) | - |
| 3.4-29 | Open the workspace's PR on GitHub (one key) | partial | mx-review | - |
| 3.4-30 | Branch naming and renaming for a workspace | partial | mx-workspace | - |
| 3.4-31 | Change the workspace's target branch | done (bb) | plugins/git | plugins/git/host/merge-base-branch.test.ts |
| 3.4-32 | Per-repo Git settings page | partial | mx-workspace; project-scoped plugin settings done (G4) | - |
| 3.4-33 | GitHub auth through the CLI login or a token, injected into git and gh, with status | done (bb) | apps/server | apps/server/src/services/machines/git-credentials.test.ts |
| 3.4-34 | Open the workspace or a file at a line in an external editor | done (bb) | apps/app + packages/local-open-targets | apps/app/src/hooks/useLocalOpenTargets.test.tsx |
| 3.4-35 | Commit history with click-through to a commit's diff | done (bb) | plugins/git | plugins/git/host/workspace-diff.test.ts |
| 3.4-36 | Uncommitted changes section | done (bb) | plugins/git | plugins/git/ui/workspace-change-summary.test.ts |
| 3.4-37 | Sidebar shows per-workspace line counts and PR state, with display toggles | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/sidebar/model.test.ts |
| 3.4-38 | Editable action prompts for create PR, fix errors, resolve conflicts, review | planned | mx-review | - |
| 3.4-39 | Experimental 'ship it' flow: agent babysits checks and merges when green | planned | mx-review | - |
| 3.4-40 | Stacked PRs | planned | mx-stacks | - |
| 3.4-41 | Create a workspace from an existing PR's branch | partial | mx-workspace | - |
| 3.4-42 | Pull requests page listing open PRs across repos | partial | core: plugins/github +mx-review | - |
| 3.4-43 | Choose where 'Open PR' goes (GitHub, a third-party PR viewer, or the issue tracker) | planned | mx-review | - |
| 3.4-44 | GitHub webhooks through the cloud service | waiting on hosted service | hosted service (pending); cloud/ | - |
| 3.4-45 | Git and review keyboard shortcuts | partial | mx-review | - |
| 7.5-1 | Add selected diff lines to the chat | done (bb) | apps/app + packages/shared-ui | apps/app/src/components/code/DiffHost.test.tsx |
| 7.5-2 | Filter the changed-files list by path | done (bb) | plugins/git | plugins/git/ui/diff/diff-file-filters.test.ts |
| 7.5-3 | Separate model setting for AI review chats | planned | mx-review | - |
| 7.5-4 | GitHub connection panel: CLI status, personal token field, test | done (bb) | apps/app | apps/server/test/public/machine-environment.test.ts |
| 7.5-5 | Git prompt settings page (general, create PR, fix errors, conflicts, review, branch naming) | planned | mx-review | - |
| 7.5-6 | Suggested commit message | done (bb) | apps/server | apps/server/test/ai/commit-message.test.ts |
| 7.5-7 | Option to treat optional checks as blocking | planned | mx-review; required flag published by plugins/github-pr-status (G3) | - |
| 7.5-8 | Deployments list for the PR with links | planned | mx-review; deployments published by plugins/github-pr-status (G3) | - |
| 7.5-9 | Edit an open PR's title, body and base | planned | mx-review | - |

## App shell and navigation

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.5-title-strip | Top strip shows workspace name, short workspace ID and hosts the chat tab strip. | partial | mx-workspace | - |
| 3.5-sidebar-toggle-back-forward | Toggle the sidebar and walk navigation history back and forward. | done (bb) | apps/app | apps/app/src/components/layout/HistoryCommandHandlers.test.tsx |
| 3.5-org-switcher | Sidebar header menu to switch organization, with Ctrl+1-9 shortcuts. | planned | mx-team | - |
| 3.5-sidebar-search-button | Search row and header magnifier open workspace search. | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/navigation/navigation.test.tsx |
| 3.5-sidebar-home | Home row in the sidebar with Cmd+Shift+H shortcut. | partial | mx-workspace | - |
| 3.5-sidebar-create | Create row and Cmd+N open a new workspace. | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/navigation/navigation.test.tsx |
| 3.5-sidebar-extra-nav | Extra sidebar destination for a pull requests page. | done (bb) | plugins/github | not cited yet |
| 3.5-sidebar-workspaces-section | Workspaces list grouped by status, project or section, with sort and project filter. | partial | mx-workspace | - |
| 3.5-repo-groups-avatars | Project groups show the repository icon, behind a setting. | partial | mx-workspace | - |
| 3.5-repo-context-menu | Project row context menu with Hide and Unhide project. | planned | mx-workspace | - |
| 3.5-add-project-menu | Add project menu: open folder, clone, quick start, recents, Cmd+Opt+A. | partial | mx-workspace | - |
| 3.5-row-states | Sidebar rows show age, working, needs-you, failed, unread, PR, diffs and other states. | partial | mx-workspace | - |
| 3.5-workspace-status | Manual workspace status (backlog to done) with an automatic fallback used everywhere. | planned | mx-workspace | - |
| 3.5-pins | Pin workspaces to a Pinned group at the top. | done (Multiplex) | mx-workspace | plugins/mx-workspace/app/sidebar/model.test.ts |
| 3.5-unread | Unread model, mark read or unread, jump to next unread. | partial | mx-workspace | - |
| 3.5-sections-drag | Custom sidebar sections with drag and drop of workspaces. | partial | mx-workspace | - |
| 3.5-home-page | Home is a flat workspace table with columns and a multi-select bulk action bar. | partial | mx-workspace | - |
| 3.5-dashboard-profile | Personal dashboard and profile page. | planned | mx-team | - |
| 3.5-command-palette | Palette with scopes, workspaces, actions, every setting, open-in apps and chats. | partial | core: apps/app + mx-workspace | - |
| 3.5-shortcut-catalog | Full default keyboard shortcut catalog from the native plan. | partial | core: apps/server + plugins | - |
| 3.5-shortcut-help-rebind | Shortcut recorder, overrides, conflict warnings and a shortcuts help dialog. | partial | core: apps/app | - |
| 3.5-zen-mode | Cmd+. hides or shows both sidebars at once. | needs core change | core: apps/app | - |
| 3.5-panel-toggles | Shortcuts to toggle left sidebar, right panel and terminal panel. | done (bb) | apps/app | not cited yet |
| 3.5-theme-toggle | Cmd+Opt+T flips between light and dark. | needs core change | core: apps/app | - |
| 3.5-app-zoom | Whole-window zoom in, out and reset. | done (bb) | apps/desktop | apps/app/src/components/layout/DesktopZoomIndicator.test.tsx |
| 3.5-footer-plan-badge | Footer badge naming the user's plan. | not planned | - | - |
| 3.5-footer-help-menu | Help popover: shortcuts, guide, docs, logs, diagnostics and version line. | partial | mx-workspace | - |
| 3.5-footer-usage | Footer usage icon or card opening the usage view. | done (bb) | plugins/provider-usage | plugins/provider-usage/app.test.tsx |
| 3.5-footer-settings | Gear in the sidebar footer opens settings. | done (bb) | apps/app | not cited yet |
| 3.5-diagnostics | Diagnostics page with environment report, copy, redacted copy and ask agent. | partial | mx-workspace | - |
| 3.5-onboarding | First run: welcome slides, sign in, connect agent, add project. | partial | core: apps/app | - |
| 3.5-sign-in | Sign in to the product account from onboarding and the account menu. | waiting on hosted service | hosted service (pending); plugins/bb-account | - |
| 3.5-deep-links | App URL scheme routes to workspaces, create, settings, themes, plans and more. | needs core change | core: apps/desktop + apps/app | - |
| 3.5-menu-bar-extra | Menu bar item with usage bars and recent workspaces. | needs core change | core: apps/desktop | - |
| 3.5-dock-badge | Dock badge counts workspaces that are unread or need the user. | done (bb) | apps/desktop | apps/desktop/test/desktop-attention.test.ts |
| 3.5-updater | In-app update check and install. | waiting on hosted service | hosted service (pending); apps/desktop | - |
| 3.5-app-menu | App menu gains toggle right sidebar and a docs link. | needs core change | core: apps/desktop | - |
| 3.5-launch-restore | Reopen the last route and chat tab on launch unless archived. | partial | mx-workspace | - |
| 3.5-feedback | Send feedback or report a bug from the app. | done (bb) | apps/app | not cited yet |
| 3.5-passport | Experimental map of the place names the user's workspaces were given. | planned | mx-workspace | - |
| 3.5-sidebar-resource-usage | Per-workspace CPU and memory readout at the bottom of the sidebar. | planned | mx-workspace | - |
| 3.5-visual-shell-style | Flat sidebar and chrome in the Multiplex look. | partial | mx-theme | - |
| 7.7-workspace-context-menu | Full workspace menu: read, pin, status, section, rename, copy link, open in, copy branch or path, archive. | partial | mx-workspace | - |
| 7.7-workspace-rename | Rename a workspace, falling back to PR title. | partial | mx-workspace | - |
| 7.7-workspace-ids | Stable short W-N ids in strip and Home. | planned | mx-workspace | - |
| 7.7-view-all-overflow | Show more link when a group exceeds eight rows. | done (Multiplex) | mx-workspace | not cited yet |
| 7.7-repo-reorder | Drag projects to reorder them. | planned | mx-workspace | - |
| 7.7-quick-open | Cmd+P file quick open. | done (bb) | apps/app | not cited yet |
| 7.7-open-in-editors | Open workspace or file in installed editors and default app. | done (bb) | packages/local-open-targets | not cited yet |
| 7.7-open-in-external-terminal | Open the workspace in an external terminal. | done (bb) | packages/local-open-targets | not cited yet |
| 7.7-async-plans | Link creates a workspace with a plan attached as a draft. | needs core change | core: apps/desktop + mx-workspace | - |
| 7.7-workspace-deep-link | Link opens a workspace or chat, queued at cold start. | needs core change | core: apps/desktop + apps/app | - |
| 7.7-experimental-flags | Experimental flags for the shell features. | partial | mx-workspace | - |
| 7.7-toasts | Toast presenter. | done (bb) | apps/app | not cited yet |
| 7.7-bundle-mic-usage | Microphone usage text in the app bundle. | done (bb) | apps/desktop | not cited yet |

## Settings and agent configuration

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.6-settings-shell | In-window settings with grouped sidebar and a section registry. | partial | core: apps/app | - |
| 3.6-settings-search | Search every settings entry and jump to it. | done (bb) | apps/app | apps/app/src/components/settings/settings-search.test.ts |
| 3.6-settings-deeplinks | Links that open a settings pane, enable a setting, add a theme or loadout. | partial | core: apps/app | - |
| 3.6-send-key | Choose Enter or Cmd+Enter to send. | needs core change | core: plugins/composer | - |
| 3.6-follow-up-mode | Default follow-up behavior while an agent is running. | done (bb) | apps/app | not cited yet |
| 3.6-agent-notifications | Notify when an agent finishes or needs input. | done (bb) | plugins/push-notifications | plugins/push-notifications/server.test.ts |
| 3.6-completion-sound | Play a chosen sound when an agent turn completes. | planned | mx-workspace | - |
| 3.6-full-disk-access | Settings row showing Full Disk Access status with a button to system settings. | partial | core: apps/app | - |
| 3.6-general-misc-toggles | Assorted general toggles: paste conversion, keep awake, auto-resume, tool-call expansion, phrase filter, artifacts tab, manual order. | partial | core: apps/app + plugins | - |
| 3.6-menu-bar-extra | Setting to show the menu bar item (see 3.5). | needs core change | core: apps/desktop | - |
| 3.6-agent-local-control-toggles | Setting allowing agents to create and edit workspaces. | partial | mx-agent-tools | - |
| 3.6-default-permission-mode | Remembered default permission mode for new chats. | done (bb) | apps/app | apps/app/src/hooks/thread-creation-options/persisted-selection-fields.test.tsx |
| 3.6-auto-permission-mode | Automatic permission mode for the agent. | done (bb) | plugins/provider-claude-code | not cited yet |
| 3.6-account-page | Account page with email, GitHub and Linear rows. | partial | mx-linear (connect and status in its settings section); account page row open | - |
| 3.6-linear-integration | Linear integration using a personal API key. | done (Multiplex) | mx-linear | plugins/mx-linear/server.test.ts |
| 3.6-billing-plan | Billing portal and plan management. | not planned | - | - |
| 3.6-enterprise-privacy | One privacy toggle disabling AI titles, branch naming and managed servers. | partial | core: apps/app | - |
| 3.6-data-export | Export the user's account data. | partial | mx-cloud | - |
| 3.6-usage-page | Usage page with plan limits and usage statistics. | partial | core: plugins/provider-usage | - |
| 3.6-usage-limit-resume | Resume work automatically when a subscription limit resets. | done (bb) | plugins/provider-retry | not cited yet |
| 3.6-theme-mode | Light, dark or system appearance. | done (bb) | apps/app | not cited yet |
| 3.6-theme-gallery | Built-in themes, theme editor, share by link, ask agent to make one. | partial | mx-theme | - |
| 3.6-low-contrast-dark | Alternate softer dark color tokens. | planned | mx-theme | - |
| 3.6-accessible-colors | Color-vision variants for added/removed and pass/fail colors. | planned | mx-theme | - |
| 3.6-code-typography-settings | Code theme, monospace font and ligatures settings. | partial | mx-theme | - |
| 3.6-sidebar-display-toggles | Toggles for sidebar diffs, colored diffs, repo icons and resource usage. | planned | mx-workspace | - |
| 3.6-keyboard-shortcuts | Rebind keyboard shortcuts in settings. | done (bb) | apps/app | apps/app/src/lib/keyboard-shortcut-settings.test.ts |
| 3.6-default-model-effort | Default model, reasoning effort and fast mode. | done (bb) | apps/app | not cited yet |
| 3.6-loadouts | Saved model and mode loadouts. | planned | mx-loadouts | - |
| 3.6-model-catalog-management | Reorder and hide models in the picker. | planned | mx-loadouts | - |
| 3.6-output-style-personality | Pick the agent's output style. | needs core change | core: plugins/provider-claude-code | - |
| 3.6-review-model | Choose the model used for AI review. | planned | mx-review | - |
| 3.6-default-plan-mode | Start new chats in plan mode by default. | planned | mx-loadouts | - |
| 3.6-claude-provider-auth | In-app agent sign-in, API key, cloud providers and custom gateway. | partial | mx-agent-tools | - |
| 3.6-multi-harness-agents | Run agents from several harnesses besides the default. | done (bb) | plugins/provider-* | not cited yet |
| 3.6-claude-chrome | Start the agent with browser tools. | done (bb) | plugins/provider-claude-code | not cited yet |
| 3.6-executable-paths | Custom agent executable path. | done (bb) | plugins/provider-claude-code | not cited yet |
| 3.6-env-vars | Environment variables for agents and scripts. | done (bb) | apps/app | not cited yet |
| 3.6-mx-mcp-tool-server | Built-in tool server giving agents the product's own tools. | planned | mx-agent-tools | - |
| 3.6-user-mcp-passthrough | User and project MCP servers reach the agent. | done (bb) | plugins/provider-claude-code | not cited yet |
| 3.6-managed-mcp-page | Settings page to add, import, authorize and monitor MCP servers. | needs core change | core: plugin SDK + mx-agent-tools | - |
| 3.6-org-mcp-servers | Organization-wide MCP servers. | planned | mx-team | - |
| 3.6-skills-support | Bundled product skill and skills in the slash menu. | partial | mx-agent-tools | - |
| 3.6-custom-prompts | User and repo prompts for general, action and branch-rename uses. | partial | mx-review | - |
| 3.6-prompt-injection | Append product text to the system prompt and first message. | done (bb) | plugins/custom-instructions | not cited yet |
| 3.6-approval-sandbox | Approval prompts and sandboxed permissions. | done (bb) | apps/server | not cited yet |
| 3.6-live-settings-policy | Setting changes apply when the agent is next idle. | done (bb) | plugins/provider-claude-code | not cited yet |
| 3.6-git-settings-tab | Git settings for user and per repo. | partial | mx-review | - |
| 3.6-repo-settings | Per-repository settings pages. | partial | mx-workspace | - |
| 3.6-remote-control | Control this machine from other devices. | waiting on hosted service | hosted service (pending); plugins/connect | - |
| 3.6-experimental-page | Experimental flags page. | done (bb) | apps/app | apps/app/src/views/SettingsView.experiments.test.ts |
| 3.6-advanced-tab | Advanced page: daemon, scrollback, executable path, diagnostics. | partial | core: apps/app | - |
| 3.6-disk-page | Disk usage and cleanup page. | done (bb) | plugins/storage-retention | not cited yet |
| 3.6-updates-about | About, version and update controls. | waiting on hosted service | hosted service (pending); apps/app | - |
| 3.6-org-settings | Organization settings and members. | planned | mx-team | - |
| 3.6-artifacts-settings | Artifacts pane: enable artifacts and the tab. | planned | mx-cloud | - |
| 3.6-connections-ports | Connections and forwarded ports for cloud workspaces. | waiting on hosted service | hosted service (pending); mx-cloud | - |
| 7.6-agent-git-tools | Agent tools for diff, review comments, PR link and target branch. | planned | mx-agent-tools | - |
| 7.6-agent-terminal-output-tool | Agent reads terminal output. | done (bb) | apps/cli | not cited yet |
| 7.6-agent-workspace-tools | Agent lists, creates, archives and renames workspaces and chats. | partial | mx-agent-tools | - |
| 7.6-notify-user-tool | Agent sends the user a notification. | planned | mx-agent-tools | - |
| 7.6-plan-mode-tool-gating | In plan mode only read tools run. | needs core change | core: plugin SDK + mx-agent-tools | - |
| 7.6-mcp-oauth | OAuth sign-in for managed MCP servers with app callback. | needs core change | core: plugin SDK + mx-agent-tools | - |
| 7.6-mcp-import | Import remote MCP servers from other tool configs. | planned | mx-agent-tools | - |
| 7.6-mcp-status-popover | Composer popover listing MCP servers, tool counts and reconnect. | needs core change | core: plugin SDK + mx-agent-tools | - |
| 7.6-in-app-agent-login | Sign in to the agent subscription with a pasted code. | partial | mx-agent-tools | - |

## Owner decisions

| id | feature | status | covered by | test |
|---|---|---|---|---|
| od-1-settings-in-window | Settings open inside the main window with Back, machine switcher, search and grouped sections. | partial | core: apps/app | - |
| od-2-loadout-grid | Default models page is a five-slot loadout grid; slot one is default; Ctrl+Cmd+1-5 switch. | planned | mx-loadouts | - |
| od-3-linear-api-key | Linear connects with a personal API key first; OAuth later. | done (Multiplex) | mx-linear | plugins/mx-linear/server.test.ts |
| od-4a-multi-repo | Workspaces spanning several repositories. | done (bb) | plugins/environment-git-worktree | not cited yet |
| od-4b-split-tabs | Split panes for chats side by side. | done (bb) | apps/app | not cited yet |
| od-4c-preview-annotation-browser-tools | Annotate browser previews and let agents drive the browser. | done (bb) | plugins/agent-annotations + plugins/browser-automation | not cited yet |
| od-4d-stacked-prs | Stacked pull requests. | planned | mx-stacks | - |
| od-4e-team-presence-sharing | Team presence and workspace sharing. | planned | mx-team | - |
| od-4f-cloud-workspaces | Workspaces running in cloud containers. | waiting on hosted service | hosted service (pending); mx-cloud | - |
| od-4g-html-artifact-publishing | Publish HTML artifacts to a shareable link. | planned | mx-cloud | - |

## Accounts, teams, remote access and integrations

| id | feature | status | covered by | test |
|---|---|---|---|---|
| 3.7-1 | Sign in to a Multiplex account (device-code browser approval) during onboarding and in Settings | waiting on hosted service | hosted service (pending); plugins/bb-account + cloud | - |
| 3.7-2 | Account page shows the signed-in user's profile including email | partial | hosted service (pending); plugins/bb-account | - |
| 3.7-3 | Plan badge (free/pro/team) and billing entitlements | not planned | - | - |
| 3.7-4 | Switch between personal and team organizations from the sidebar header menu | planned | mx-team | - |
| 3.7-5 | Organization members: list, roles, invite links, join, remove, leave | planned | mx-team | - |
| 3.7-6 | See which teammates are online and what they are working on | planned | mx-team | - |
| 3.7-7 | Poke a teammate to get their attention | planned | mx-team | - |
| 3.7-8 | Watch shared workspaces and get @mention notifications on comments | planned | mx-team | - |
| 3.7-9 | Share a workspace's transcript with teammates read-only | planned | mx-team | - |
| 3.7-10 | Team home in the sidebar listing teammates' shared workspaces | planned | mx-team | - |
| 3.7-11 | See workspaces running on your other computers | done (bb) | apps/server machines + plugins/thread-list | apps/cli/src/__tests__/command-output/machine.test.ts |
| 3.7-12 | Live entity-change stream between the app and its backend | done (bb) | apps/server realtime WS | not cited yet |
| 3.7-13 | Control this computer remotely from a phone or another device after pairing | partial | hosted service (pending); plugins/connect + cloud | - |
| 3.7-14 | Mobile and web client to drive agents away from the desk | partial | hosted service (pending); apps/mobile + cloud | - |
| 3.7-15 | Run workspaces on cloud machines instead of the local computer | done (bb) | plugins/environment-modal-sandbox | plugins/environment-modal-sandbox/server.test.ts |
| 3.7-16 | A full remote desktop computer in the cloud | waiting on hosted service | hosted service (pending); mx-cloud | - |
| 3.7-17 | Environment variables and secrets for cloud workspaces | done (bb) | plugins/secrets, machine env, environment-modal-sandbox | apps/cli/src/__tests__/command-output/machine-environment.test.ts |
| 3.7-18 | Direct access to a cloud workspace: terminal, ports and files | done (bb) | apps/server terminals/files on any machine | apps/cli/src/__tests__/command-output/terminal.test.ts |
| 3.7-19 | Keep files in sync between a local folder and a cloud workspace | planned | mx-cloud | - |
| 3.7-20 | Bring a cloud workspace's work back to this computer | partial | mx-cloud | - |
| 3.7-21 | Let an agent in a cloud workspace run commands on the local computer | done (bb) | apps/server terminals | plugins/mcp/src/mcp-handler.test.ts |
| 3.7-22 | Shareable URLs for a running dev server preview | waiting on hosted service | hosted service (pending); plugins/connect | - |
| 3.7-23 | Connect the code-host account used for PRs and issues | done (bb) | plugins/github, plugins/github-pr-status, apps/server git-credentials | plugins/github/app.logic.test.ts |
| 3.7-24 | Receive code-host webhooks for instant PR/check updates | waiting on hosted service | hosted service (pending); cloud + mx-review | - |
| 3.7-25 | Issue-tracker integration with a personal API key: search, view, start workspaces | done (Multiplex) | mx-linear | plugins/mx-linear/server.test.ts |
| 3.7-26 | Browse code-host issues and start a workspace from one | done (bb) | plugins/github | plugins/github/app.logic.test.ts |
| 3.7-27 | Scheduled recurring agent work (routines) | done (bb) | plugins/automations, plugins/scheduled-send | plugins/automations/src/automations.test.ts |
| 3.7-28 | Complete command-line tool for workspaces, chats, repos, models, auth, remote and previews | partial | core: apps/cli + mx-workspace | - |
| 3.7-29 | Programmatic API access for scripts and outside tools | done (bb) | packages/sdk, plugins/mcp, plugin http token routes | plugins/mcp/src/mcp-handler.test.ts |
| 3.7-30 | multiplex:// links open a workspace, chat, settings page or prefilled create | needs core change | core: apps/desktop | - |
| 3.7-31 | Open a link carrying a plan to create a workspace with that plan attached | needs core change | core: apps/desktop + mx-workspace | - |
| 3.7-32 | OAuth sign-in for MCP servers managed by the app | planned | mx-agent-tools | - |
| 3.7-33 | Publish HTML artifacts for teammates to view and comment | planned | mx-cloud | - |
| 3.7-34 | Team-shared prompt snippets | planned | mx-team | - |
| 3.7-35 | Share a loadout or theme with a link others can import | planned | mx-loadouts | - |
| 3.7-36 | List signed-in devices and revoke one | done (bb) | apps/server access + apps/app settings | apps/server/test/services/access/access-service.test.ts |
| 3.7-37 | Model catalog kept current without an app update | done (bb) | plugins/provider-* | apps/cli/src/__tests__/command-output/provider.test.ts |
| 3.7-38 | Export all of the user's data | done (bb) | apps/cli server export, server-archive | apps/cli/src/__tests__/command-output/server-export.test.ts |
| 3.7-39 | Guided onboarding for a new team member | planned | mx-team | - |
| 3.7-40 | Record where work came from when started from a chat-tool message | waiting on hosted service | hosted service (pending); cloud + mx-team | - |
| 7.8-1 | Plan badge in the sidebar footer | not planned | - | - |
| 7.8-2 | Invite landing page and joining an organization from a link | planned | mx-team | - |
| 7.8-3 | Keyboard shortcuts to switch organizations | planned | mx-team | - |
| 7.8-4 | End-to-end encrypted remote control over the relay | partial | mx-cloud | - |
| 7.8-5 | QR code and one-time code pairing, valid for minutes and single use | partial | hosted service (pending); plugins/connect + cloud | - |
| 7.8-6 | Keep this computer awake while remote control is on | done (bb) | plugins/keep-awake | plugins/keep-awake/host.test.ts |
| 7.8-7 | CLI reference client: pair with a host and call its API | done (bb) | apps/cli | apps/cli/src/__tests__/command-output/plugin-rpc.test.ts |
| 7.8-8 | Issue-tracker settings: connect key, refresh, disconnect; issue markdown into chat | done (Multiplex) | mx-linear | plugins/mx-linear/app.test.tsx |
| 7.8-9 | Install the command-line tool on PATH from Settings | done (bb) | apps/server system cli-command | not cited yet |
| 7.8-10 | Sign out and keep the account session fresh | waiting on hosted service | hosted service (pending); plugins/bb-account | - |
| 9-1 | In-app updater: check, download and install new versions | waiting on hosted service | hosted service (pending); apps/desktop + cloud | - |
| 9-2 | About/updates page with changelog | done (bb) | apps/app settings | apps/app/src/components/app-update/AppUpdateHost.test.tsx |
| 9-3 | Restart automatically to apply updates | done (bb) | apps/desktop, apps/cli updates | apps/cli/src/__tests__/command-output/plugin-updates.test.ts |
| 9-4 | Billing portal | not planned | - | - |
| 9-5 | Terminals and ports for cloud workspaces | done (bb) | apps/server terminals, plugins/connect | not cited yet |
| 9-6 | Connections page listing forwarded ports | partial | mx-workspace | - |
| 9-7 | Chat with an agent running in a cloud workspace | done (bb) | apps/server, environment-modal-sandbox | plugins/environment-modal-sandbox/server.test.ts |
| 9-8 | Code-host App connection (installation-based auth) | waiting on hosted service | hosted service (pending); cloud | - |
| 9-9 | Additional agent providers beyond the default | done (bb) | plugins/provider-codex, provider-acp, provider-pi | plugins/provider-acp/src/agents.test.ts |
| 9-10 | Mix agents from different providers in one workspace | done (bb) | provider plugins + composer | not cited yet |
| 9-11 | Goal mode for the Codex provider | done (bb) | plugins/provider-codex | plugins/provider-codex/src/session-params.test.ts |
| 9-12 | Sync skills, commands and MCP servers between agent CLIs | partial | mx-agent-tools | - |
| 9-13 | Tool-approval policy for the Codex provider | done (bb) | plugins/provider-codex | not cited yet |
| 9-14 | Workspaces spanning several repositories | done (bb) | plugins/environment-git-worktree | apps/server/test/public/public-environment-repos.test.ts |
| 9-15 | Team notification inbox | planned | mx-team | - |
| 9-16 | Personal dashboard and profile page for team use | planned | mx-team | - |
| 9-17 | Organization-provided MCP servers for all members | planned | mx-team | - |
| 9-18 | Organization settings beyond members (managed prompts, defaults) | planned | mx-team | - |
| 9-19 | Split panes showing several chats side by side | done (bb) | apps/app split layout | apps/app/src/views/thread-detail/splitPaneCommands.test.ts |
| 9-20 | Annotate elements in the preview browser for the agent | done (bb) | plugins/agent-annotations | plugins/agent-annotations/annotations.test.ts |
| 9-21 | Let agents drive the preview browser | done (bb) | plugins/browser-automation | plugins/browser-automation/server.test.ts |
| 9-22 | Publish HTML artifacts with versions and comments | planned | mx-cloud | - |
| 9-23 | Organization artifact templates | planned | mx-cloud | - |
| 9-24 | Artifacts page listing published artifacts | planned | mx-cloud | - |
| 9-25 | Stacked pull requests | planned | mx-stacks | - |
| 9-26 | Zoom the whole interface | done (bb) | apps/desktop | apps/desktop/test/desktop-zoom.test.ts |
| 9-27 | Git identity for cloud workspaces | done (bb) | apps/server machines | apps/server/src/services/machines/git-credentials.test.ts |
| 9-28 | SSH key path for cloud git access | done (bb) | apps/server machines | not cited yet |
| 9-29 | Remote execution tools and 'always allow local commands' for cloud agents | partial | mx-agent-tools | - |
| 9-30 | File sync for cloud workspaces | planned | mx-cloud | - |
| 9-31 | API access to a workspace from outside tools | done (bb) | packages/sdk, plugins/mcp | not cited yet |
| 9-32 | Send feedback and submit prompt ideas from the app | partial | mx-cloud | - |
| 9-33 | Organization lock on the default permission mode | planned | mx-team | - |
| 9-34 | Managed settings pushed by an organization | planned | mx-team | - |

## Later additions

| id | feature | status | covered by | test |
|---|---|---|---|---|
| m4-3.1-L1 | Fork a chat into a new workspace whose files match the chosen turn's checkpoint. | done (Multiplex) | mx-checkpoints | plugins/mx-checkpoints/server.test.ts |
| m4-3.1-L2 | A forked workspace resumes a real copy of the source conversation, not a summary. | done (Multiplex) | bb core + mx-workspace | plugins/provider-claude-code/src/bridge/session-fork.test.ts |
| m4-3.1-L3 | The forked chat shows where it was forked from. | done (bb) | apps/app | apps/app/src/components/secondary-panel/info/ThreadInfo.test.tsx |
| m4-3.1-L4 | Show a live 'compacting' status while the agent compacts its context. | done (bb) | packages/thread-view + apps/app | packages/thread-view/test/timeline-row-title.test.ts |
| m4-3.1-L5 | Arrow-key/next-previous navigation continues through rows of other machines, team and cloud. | partial | mx-workspace; sidebar navigation helper done (G27) | - |
| m4-3.1-L6 | Terminals restyle immediately when the theme or light/dark mode changes. | done (bb) | apps/app terminal | apps/app/src/components/thread/terminal/ThreadTerminalView.test.ts |
| m4-3.1-L7 | Unsaved file edits prompt for save, discard or cancel when their tab is closed. | needs core change | core: apps/app secondary panel + plugins/monaco-editor | - |
| m4-3.1-L8 | The agent sign-in terminal must not leak into workspace terminal lists or attach. | not planned | - | - |
| m4-3.1-L9 | While the base branch is being fetched, the new workspace says it is fetching. | done (bb) | plugins/environment-git-worktree | plugins/environment-git-worktree/warm-pools.test.ts |
| m4-3.1-L10 | Sidebar and Home mark a workspace whose pull request is in the merge queue. | partial | mx-workspace | - |
| m4-3.1-L11 | Review file list corners follow the theme's radius token. | not planned | - | - |
| m4-3.1-L12 | No separate welcome window; onboarding happens inside the main window. | done (bb) | apps/app onboarding | not cited yet |
| m4-3.1-L13 | Read every check of a pull request past the first 100, keeping the required flag. | done (bb) | plugins/github-pr-status | plugins/github-pr-status/host/batch.test.ts |
| m4-3.1-L14 | Syntax-highlight performance test must be stable under machine load. | not planned | - | - |
| m4-3.1-L15 | Remove the stale dev flag from daemon docs; relay e2e test pairs through end-to-end encryption. | done (Multiplex) | native/crates/mxd | not cited yet |
| m4-3.1-L16 | Review light, dark and high-contrast renders of every surface; test selection quoting and dictation. | partial | mx-theme | - |
| m4-3.1-L17 | Delete the stray 88 MB build leftover from the agent sidecar. | done (Multiplex) | — | not cited yet |
| m4-3.1-dropped-1 | Select several workspaces on Home and archive or restore them together. | partial | mx-workspace | - |
| m4-3.1-dropped-2 | Hide projects in the sidebar and drag to reorder them. | partial | mx-workspace | - |
| m4-3.2-multi-repo | One workspace can cover several repositories, each with its own worktree on a shared branch. | done (bb) | plugins/environment-git-worktree + apps/server environments | plugins/environment-git-worktree/host.test.ts |
| m4-3.2-multi-repo-git | Per-repository git status, diff, commit, push, PR and checks with a repo picker; combined counts. | partial | mx-review | - |
| m4-3.2-multi-repo-checkpoints | Turn checkpoints and rollback cover every repository of a multi-repo workspace. | planned | mx-checkpoints (main folder only so far) | - |
| m4-3.2-split-tabs | Divide the main area into panes, one chat each, with keys to move focus and a remembered layout. | done (bb) | apps/app split layout | apps/app/src/lib/split-layout/atoms.test.ts |
| m4-3.2-preview-annotation | Annotate elements in the preview and attach the note with element details to the prompt. | partial | core: plugins/agent-annotations | - |
| m4-3.2-agent-browser-tools | Agents drive the app's preview browser: navigate, click, read, screenshot. | done (bb) | plugins/browser-automation | plugins/browser-automation/host.test.ts |
| m4-3.2-stacked-prs | Stacked pull requests: base a workspace on another's branch, submit chained PRs, restack, retarget. | planned | mx-stacks | - |
| m4-3.2-presence | Show whether teammates are online, away or offline, and which shared workspace each has open. | planned | mx-team | - |
| m4-3.2-pokes | Nudge a teammate so they get a notification. | planned | mx-team | - |
| m4-3.2-workspace-sharing | Share a workspace's transcript read-only with the whole team or picked people, kept up to date. | planned | mx-team | - |
| m4-3.2-watchers-mentions | Watch a shared workspace and comment on it with @mentions. | planned | mx-team | - |
| m4-3.2-team-notifications | Team inbox that collects nudges, mentions, comments and activity on watched workspaces, with system alerts and per-type switches. | planned | mx-team | - |
| m4-3.2-team-sidebar-home | Team area in the sidebar (people, who is online, shared workspaces) plus a team filter on Home. | planned | mx-team | - |
| m4-3.2-dashboard-profile | Member profile page with avatar, role, presence and shared workspaces. | planned | mx-team | - |
| m4-3.2-team-onboarding | After joining an org, show once a welcome listing its managed settings, MCP servers and snippets. | planned | mx-team | - |
| m4-3.2-org-settings | Admin pages for org general settings, managed settings, MCP servers, prompts and snippets. | planned | mx-team | - |
| m4-3.2-managed-settings | Org-managed settings every member's app applies, including a cap on the permission mode. | needs core change | core: apps/server settings + thread create + mx-team | - |
| m4-3.2-org-mcp-servers | MCP servers defined by an organization reach every member's agents; each member can switch them off. | needs core change | core: plugin SDK + provider MCP injection + mx-team | - |
| m4-3.2-shared-snippets-prompts | Read-only team snippets, and team prompts applied ahead of personal and repo instructions. | planned | mx-team | - |
| m4-3.2-html-artifacts-publishing | Publish an HTML artifact privately, to the org or by public link; versions, comments, unpublish. | planned | mx-cloud | - |
| m4-3.2-artifacts-page | Artifacts page listing my and my org's published artifacts with version picker and comments. | planned | mx-cloud | - |
| m4-3.2-artifact-templates | Team-provided starting templates for agent-made artifacts; artifacts shared with the team act as its showcase. | planned | mx-cloud | - |
| m4-3.2-artifacts-settings | Artifacts settings show published count and org templates with a manage link for admins. | planned | mx-cloud | - |
| m4-3.2-feedback | Send feedback or submit a prompt idea from the app to our own service (shortcut). | partial | mx-cloud | - |
| m4-3.2-cloud-workspaces | Cloud workspaces: create, run an agent remotely, read-only transcript and composer in the app. | partial | mx-cloud | - |
| m4-3.2-agent-providers | A second agent CLI harness per chat, so one workspace can mix agents. | done (bb) | plugins/provider-codex | plugins/provider-codex/src/translator.test.ts |
| m4-3.2-codex-sandbox-policy | Map each permission mode to the second agent's approval and sandbox policy. | done (bb) | plugins/provider-codex | plugins/provider-codex/src/session-params.test.ts |
| m4-3.2-sync-agent-configs | Copy MCP server, skill and command setups from one agent CLI's config to another, previewing the changes first. | partial | mx-agent-tools | - |
| m4-3.2-updater-client | In-app update check, signature check, download and staged install. | done (bb) | apps/desktop updater | apps/desktop/test/desktop-auto-update.test.ts |
| m4-10-01 | Real updates for users and restart-on-update. | waiting on hosted service | hosted service (pending); apps/desktop + cloud | - |
| m4-10-02 | Paid plans and billing. | not planned | - | - |
| m4-10-03 | Connect a GitHub App and receive webhooks for instant PR/check updates. | waiting on hosted service | hosted service (pending); cloud + mx-review | - |
| m4-10-04 | Phone client for watching and steering agents. | waiting on hosted service | hosted service (pending); apps/mobile | - |
| m4-10-05a | Container image for cloud workspaces. | waiting on hosted service | hosted service (pending); mx-cloud | - |
| m4-10-05b | A full remote desktop computer in the cloud. | waiting on hosted service | hosted service (pending); mx-cloud | - |
| m4-10-05c | Open a terminal, ports and files of a cloud workspace directly. | done (bb) | apps/server machines + apps/cli | apps/cli/src/__tests__/command-output/terminal.test.ts |
| m4-10-05d | Keep files in sync between a local folder and a cloud workspace. | planned | mx-cloud | - |
| m4-10-05e | Bring a cloud workspace's conversation and work back to this computer. | partial | mx-cloud | - |
| m4-10-05f | An agent in a cloud workspace runs a command on the local computer. | done (bb) | apps/server terminals + plugins/mcp | plugins/mcp/src/mcp-handler.test.ts |
| m4-10-05g | Terminals and listening ports for cloud workspaces. | done (bb) | apps/server terminals + mx-workspace | plugins/mx-workspace/server.test.ts |
| m4-10-05h | Forwarded ports and shareable preview URLs for workspaces. | waiting on hosted service | hosted service (pending); plugins/connect + cloud | - |
| m4-10-05i | Git identity and SSH access for cloud workspaces. | done (bb) | apps/server machines | apps/server/src/services/machines/git-credentials.test.ts |
| m4-10-05j | Remote execution tools and a standing 'allow local commands' approval for cloud agents. | partial | mx-agent-tools | - |
| m4-10-06 | Scheduled or triggered agent runs (routines). | partial | core: plugins/automations | - |
| m4-10-07a | Verify the second agent CLI against a real paid account. | waiting on hosted service | hosted service (pending); plugins/provider-codex | - |
| m4-10-07b | Other agent harnesses over the Agent Client Protocol (incl. editor-made agents). | done (bb) | plugins/provider-acp | packages/provider-bridge-acp/src/bridge/bridge.test.ts |
| m4-10-07c | Goal mode for the second agent CLI. | done (bb) | plugins/provider-codex | plugins/provider-codex/src/goal-card.test.tsx |
| m4-10-08 | Start work from a team chat message and link results back. | waiting on hosted service | hosted service (pending); cloud | - |
| m4-10-09 | Programmatic access to the app with keys. | done (bb) | apps/server REST + packages/sdk + apps/cli + plugins/mcp | not cited yet |
| m4-10-10 | Zoom the whole window in and out. | done (bb) | apps/desktop | apps/desktop/test/desktop-zoom.test.ts |
| m4-10-11a | Environment variables and secrets for remote/cloud workspaces. | done (bb) | plugins/secrets + machine env | apps/cli/src/__tests__/command-output/machine-environment.test.ts |
| m4-10-11b | API access to workspaces from outside the app. | done (bb) | apps/server REST + packages/sdk + apps/cli | not cited yet |
| m4-10-12 | Team extras never in the matrix: assignees, shared sections/pins, org env vars, webhook automations, org machine images, team reviews. | not planned | - | - |

## Keyboard shortcuts

| id | feature | status | covered by | test |
|---|---|---|---|---|
| m3-6-1 | ⌘N: New workspace | done (Multiplex) | plugins/mx-workspace | apps/server/test/system/app-keybindings.test.ts |
| m3-6-2 | ⌘⇧N: Start a workspace from a pull request, branch or issue | planned | mx-workspace | - |
| m3-6-3 | ⌘⌥A: Add a repository/project | planned | mx-workspace; Add project from a plugin done (G30) | - |
| m3-6-4 | ⌘⇧A: Archive the current workspace | partial | mx-workspace | - |
| m3-6-5 | ⌘K: Command palette | done (bb) | apps/app | apps/app/src/components/commands/CommandPalette.test.tsx |
| m3-6-6 | ⌘P: Quick open a file | done (bb) | apps/app | apps/app/src/views/thread-detail/ThreadDetailView.contract.test.tsx |
| m3-6-7 | ⌘⇧F: Search file contents in the workspace | done (Multiplex) | mx-files | plugins/mx-files/app.test.tsx |
| m3-6-8 | ⌘⇧H: Go to Home | partial | mx-workspace | - |
| m3-6-9 | ⌘B: Show/hide the left sidebar | done (bb) | apps/app | apps/app/src/components/commands/AppCommandProvider.test.tsx |
| m3-6-10 | ⌘⌥B: Show/hide the right inspector | partial | mx-workspace | - |
| m3-6-11 | ⌘J: Show/hide the panel holding terminals and run output | done (bb) | apps/app | apps/app/src/components/secondary-panel/ThreadSecondaryPanel.collapseControl.test.tsx |
| m3-6-12 | ⌘.: Distraction-free mode hiding sidebar and panels | needs core change | core: apps/app + packages/domain | - |
| m3-6-13 | ⌘[ / ⌘]: Navigate back / forward | done (bb) | apps/app | apps/app/src/components/layout/HistoryCommandHandlers.test.tsx |
| m3-6-14 | ⌘1…⌘9: Jump to sidebar workspace 1–9 | partial | mx-workspace; sidebar navigation helper done (G27, upstream.md 8q) | - |
| m3-6-15 | ⌘⌥↑ / ⌘⌥↓: Previous / next workspace | partial | mx-workspace; sidebar navigation helper done (G27) | - |
| m3-6-16 | ⌘⌥L: Jump to the next workspace needing attention | planned | mx-workspace | - |
| m3-6-17 | ⌘⇧U: Jump to the next unread workspace | planned | mx-workspace | - |
| m3-6-18 | ⌘⌥P: Pin / unpin the workspace | partial | mx-workspace | - |
| m3-6-19 | ⌘⇧C: Copy a link to the workspace | partial | mx-workspace | - |
| m3-6-20 | ⌘O / ⌘⇧O: Open workspace in the preferred app / choose an app | partial | core: apps/app | - |
| m3-6-21 | ⌘⌥R: Reveal the workspace in the file manager | partial | core: apps/app | - |
| m3-6-22 | ⌘⌥,: Open this project's settings | partial | mx-workspace; settings target for one project done (G4) | - |
| m3-6-23 | ⌘⌥T: Toggle light / dark appearance | needs core change | core: apps/app + mx-theme | - |
| m3-6-24 | ⌘+ / ⌘− / ⌘0: Change text size (zoom) | done (bb) | apps/desktop | apps/desktop/test/menu.test.ts |
| m3-6-25 | ⌃1…⌃9, ⌃`: Switch organization / previous organization | planned | mx-team | - |
| m3-6-26 | ⌘T: New chat tab in the workspace (terminal focused: new terminal) | partial | mx-workspace | - |
| m3-6-27 | ⌘W: Close the current tab (terminal: close it; none: close window) | partial | mx-workspace | - |
| m3-6-28 | ⌘⇧T: Reopen the last closed tab | done (bb) | apps/app | apps/app/src/components/secondary-panel/SidebarSplitContainer.navigation.test.tsx |
| m3-6-29 | ⌃Tab / ⌃⇧Tab, ⌘⇧] / ⌘⇧[: Next / previous tab | partial | mx-workspace | - |
| m3-6-30 | ⌘⌥↩: Fork the chat into a new tab | partial | mx-workspace | - |
| m3-6-31 | ⌘L: Focus the composer, or quote the selection into it | partial | core: apps/app | - |
| m3-6-32 | ⌘U: Attach a file to the message | needs core change | core: apps/app + plugins/composer | - |
| m3-6-33 | ⌘/: Open the model picker | done (bb) | apps/app | apps/app/src/components/pickers/ModelReasoningPicker.test.tsx |
| m3-6-34 | ⌘⇧/: Cycle reasoning effort | done (bb) | apps/app | apps/app/src/components/pickers/ModelReasoningPicker.test.tsx |
| m3-6-35 | ⌘⇧E: Toggle fast mode | planned | mx-loadouts | - |
| m3-6-36 | ⌃⌘1…⌃⌘5: Apply saved model loadout 1–5 | planned | mx-loadouts | - |
| m3-6-37 | ⌘I: Link an issue to the chat | done (Multiplex) | mx-linear | plugins/mx-linear/app.test.tsx |
| m3-6-38 | ⌘;: Insert a saved snippet | partial | mx-loadouts | - |
| m3-6-39 | ⌃⇧D: Start / stop dictation | needs core change | core: plugins/composer + apps/app | - |
| m3-6-40 | ⌘⇧V: Paste copied files as paths in the composer | needs core change | core: plugins/composer | - |
| m3-6-41 | ⌘⇧⌫: Stop the running agent | needs core change | core: apps/app + packages/domain | - |
| m3-6-42 | ⌘⇧↩: Approve the proposed plan | needs core change | core: apps/app | - |
| m3-6-43 | ⇧⌘J: Jump to the pending request | needs core change | core: apps/app | - |
| m3-6-44 | ⌘F / ⌘G / ⌘⇧G: Find in chat, terminal or file; next / previous match | partial | core: apps/app | - |
| m3-6-45 | ⌘⌥C: Copy a condensed transcript | planned | mx-workspace | - |
| m3-6-46 | ⌃O: Expand or collapse every tool call | needs core change | core: apps/app | - |
| m3-6-47 | ⌘⇧Y: Ask the agent to commit and push | planned | mx-review | - |
| m3-6-48 | ⌘⇧P: Create a pull request | planned | mx-review | - |
| m3-6-49 | ⌘⇧L: Pull latest / sync with base | planned | mx-review | - |
| m3-6-50 | ⌘⇧M: Merge the pull request | partial | mx-review | - |
| m3-6-51 | ⌘⇧X: Ask the agent to fix failing checks | planned | mx-review | - |
| m3-6-52 | ⌘⇧G: Open the pull request on GitHub | partial | mx-review | - |
| m3-6-53 | ⌘⇧D: Open the diff / changes view | done (bb) | plugins/git | plugins/git/app.test.tsx |
| m3-6-54 | ⌘⇧R: Run an AI code review | planned | mx-review | - |
| m3-6-55 | ⌘⌥U: Show uncommitted changes | partial | mx-review; Git Diff tab scope target done (G2) | - |
| m3-6-56 | ⌘⌥J / ⌘⌥K: Next / previous review comment in the diff | planned | mx-review; core annotation slot done (G1) | - |
| m3-6-57 | ⌃⌘↩: Send review comments to the agent | planned | mx-review; core annotation slot done (G1) | - |
| m3-6-58 | ⌃V: Mark the focused file viewed / not viewed | partial | mx-review | - |
| m3-6-59 | ⌘R: Run / stop the workspace run script | partial | mx-workspace | - |
| m3-6-60 | ⌘⇧B: Open the workspace's localhost page | planned | mx-workspace | - |
| m3-6-61 | ⌃⌘T: Open a large terminal | partial | core: apps/app | - |
| m3-6-62 | ⌘L (terminal, file, diff): Quote the selected text into the chat | partial | core: apps/app + plugins/git | - |
| m3-6-63 | ⌘K, ⇧↩, ⌘⌫, ⌘←/→, ⌥←/→: Terminal editing keys (clear, newline, delete line, line/word moves) | needs core change | core: apps/app | - |
| m3-6-64 | ⌘E / ⌘S: Edit / save a file in a file tab | partial | core: plugins/monaco-editor | - |
| m3-6-65 | ⌘⌥/: Open the keyboard shortcuts page | partial | mx-workspace | - |
| m3-6-66 | ⌘,: Open settings | done (bb) | apps/app | apps/server/test/system/app-keybindings.test.ts |
| m4-6-1 | ⌘D: Split / unsplit the chat area | partial | mx-workspace | - |
| m4-6-2 | ⌘⌥← / ⌘⌥→: Focus the left / right pane while split | done (bb) | apps/app | apps/app/src/components/secondary-panel/SidebarSplitContainer.navigation.test.tsx |
| m4-6-3 | ⌃⌘A: Annotate the preview page (Esc exits) | partial | core: plugins/agent-annotations | - |
| m4-6-4 | ⌘⌥F: Send feedback | partial | mx-cloud | - |
| m4-6-5 | ⌃⌘S: New stacked workspace on top of this one | planned | mx-stacks | - |

