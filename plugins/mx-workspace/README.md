# Workspaces

Multiplex's default layout. The sidebar lists **projects**, and under each
project its **workspaces**. A workspace is every chat that shares one
environment (usually a git worktree), so a second chat started in the same
worktree joins the same row instead of adding another one.

The plugin ships with Multiplex and is selected for new installs. Pick bb's
own list under **Settings → Appearance → Sidebar thread list** to get bb's
whole layout back: the header shows the chat title again and the chat tabs go
away, without disabling anything. (Set **Navigation** to the icon rail for
bb's left rail too; new installs use the list of rows above the sidebar.) An
install imported from bb keeps the layout it had.

## Sidebar

- **Pinned** workspaces first, then **Projects**. Projects start expanded;
  a project row collapses and expands its workspaces and, collapsed, shows how
  many it holds. Hover a project for **+**, which opens the composer in that
  project. Past eight workspaces a project shows **View all**; the open
  workspace stays visible either way.
- One row per workspace, titled by its first chat, newest first:
  - a glyph for its state: bb's working or waiting glyph while any of its
    chats runs, otherwise its pull request (open, draft, merged, closed, or a
    red cross when checks fail, changes are requested, or it conflicts),
    otherwise a branch;
  - a thin bar on the left edge while it works (green, pulsing gently unless
    the system asks for reduced motion) or needs you (the attention colour);
  - the title in full weight while something is unread or waiting for you,
    and quieter once read; a long title is cut in the middle, so its end
    stays readable;
  - the number of chats when there is more than one;
  - lines added and removed against the merge base (`+3.1k -338`), or, with
    no changes, how long ago it was last active (`22m`, `10h`, `7d`);
  - on hover or keyboard focus, **Pin** / **Unpin** and **Archive** (archives
    every chat in the workspace, with bb's undo toast).
- Clicking a workspace reopens the chat you last had open in it. Right-click
  opens bb's chat menu for its first chat. The row's accessible name includes
  the branch and the status, so state is never shown by colour alone.

## Header and chat tabs

The chat's top strip becomes one row: the project's initial and the
workspace's name (its environment, else its branch without bb's `bb/` prefix
and thread id suffix), then a tab per chat in the workspace, then a few small
buttons. The strip uses the sidebar tone and, with the Multiplex theme, is
2.25rem tall:

- one tab per chat, oldest first, with a working glyph while it runs; the
  active tab is underlined with the theme's warm accent (the
  `--timeline-accent` token, which the Multiplex theme sets to its highlight
  colour); clicking a tab opens that chat and its close button archives it;
- **+** opens an **Untitled** tab: a new-chat page for the same workspace
  with bb's composer and a button per chat that adds its transcript to the
  prompt. Sending creates the chat in the same worktree;
- **Changes** (`+3.1k -338` once there are changes) opens the Git plugin's
  Diff tab in the side panel;
- **Run** runs the workspace's run script and shows its output in the
  inspector, which stays on the changes;
- the panel button toggles the **Workspace** inspector (also **Toggle
  workspace inspector** in the command palette).

The tabs are a real tab list: each tab is named by its chat for screen
readers, and the Untitled tab takes keyboard focus. If **Thread header
title** in Settings names another plugin (or bb's own title), the tabs move
to a row of their own under the header.

bb's **Fork** on a message starts a new chat in the same workspace, so it
shows up as a new tab. This plugin adds **Fork to new workspace**, which
forks the conversation up to that message into a fresh worktree on the same
machine.

## Workspace inspector

A **Workspace** tab in the chat's side panel, split in two. It opens by
itself the first time a workspace is shown in a window at least 1200 px wide;
after that it stays as you leave it.

- **Top:** the branch and the branch it merges into, the pull request (number,
  state, title, link), and the changed files with `+/-` per file and a small
  added / modified / deleted mark. Clicking a file or **Open diff** opens the
  Git plugin's Diff tab.
- **Bottom:** three tabs.
  - **Run**: the run command, whether the last run is still going, its recent
    output, **Run** / **Restart**, **Stop**, and **Open terminal**.
  - **Setup**: what happened to the setup script when bb created the
    worktree (running, finished and how long it took, failed, cancelled, or
    not run), with the output bb recorded. **Run setup again** runs the setup
    command in a new terminal tab.
  - **Ports**: the TCP ports that processes running inside the workspace
    listen on, each a link to `http://localhost:<port>`, plus local URLs the
    run output mentions.

bb's side panel shows one tab at a time, so the inspector holds both halves
itself; bb's own Diff and terminal tabs stay available next to it.

## Scripts

**Run** (also **Run workspace script** in the command palette, Mod+Alt+R by
default: ⌥⌘R on macOS, Ctrl+Alt+R elsewhere; bb keeps Mod+R for reloading the
window) reads the run script from the workspace's checkout:

```toml
# .multiplex/settings.toml
[scripts]
run = "pnpm dev"
runMode = "concurrent" # optional; by default a new run stops the last one
setup = "pnpm install" # optional; used by "Run setup again"
```

If `.multiplex/settings.toml` has no `run` (or `setup`), the plugin falls back
to the same keys in the two older settings files that bb's own workspace layout
plugin reads (the full list, in order, is `SETTINGS_FILES` in
`app/scripts/settings.ts`), so repositories already set up for that plugin keep
working.

bb runs `.bb-env-setup.sh` itself when it creates a worktree; that is the run
the Setup tab reports. **Run setup again** (also **Run workspace setup
script** in the command palette) runs `[scripts] setup` when it is set,
otherwise `env bash .bb-env-setup.sh` when the file exists. bb has no API to
re-run its own provisioning hook, so the re-run happens in a terminal tab and
does not change the environment's recorded setup state.

## How it works

- The sidebar replaces bb's thread list through
  `app.slots.experimental_threadList` (`mx-workspace/workspaces`), the header
  title through `experimental_threadHeaderTitle` (the strip with the tabs),
  and `experimental_threadHeaderRow` holds the tabs only when another header
  title is chosen. The Untitled page is a hidden `navPanel`
  (`/plugins/mx-workspace/new/<environmentId>`); its header shows the same
  strip with the Untitled tab.
- Both header slots read the `sidebar.threadListProvider` and
  `threadHeader.titleProvider` preferences through
  `useSdk().system.uiPreferences` (on mount, on window focus and every 30 s)
  and draw nothing of their own unless this plugin's list is the chosen one;
  under Automatic they follow whether the list is on screen. The last answer
  is kept in local storage so a reload does not flash the other layout.
- The inspector is an `experimental_tab` (`workspace`, fixed, thread context).
  Changed files and totals come from the Git plugin's `status` read, pull
  requests from the GitHub PR Status plugin's `pullRequests` read; without
  either plugin those parts are left out. Run state and output come from
  `sdk.terminals` (the terminal titled `Run`); the setup report comes from the
  workspace's first chat's `system/thread-provisioning` events.
- Ports come from this plugin's own host entry (`host.ts`). On macOS and Linux
  it runs `lsof` on the workspace's machine to list TCP listeners and their
  working directories, and keeps the processes whose working directory is
  inside the workspace. The server entry forwards the app's `listeningPorts`
  RPC to that machine. Without `lsof` the tab says ports are not available
  there.
- Which projects are expanded and the last chat opened in each workspace are
  kept in this browser's local storage.
- New installs get `mx-workspace/workspaces` as the installation default of
  the `sidebar.threadListProvider` preference and `navigation/top-list` for
  `sidebar.navigationProvider` (the server writes both once, at the first
  boot of a new database). A database that already existed, such as one
  imported from bb, gets `thread-list/thread-list` instead (or stays on
  Automatic when it has plugins of its own installed) and keeps bb's rail.
  Under Automatic, Multiplex ranks its own bundled plugins after bb's, so
  Automatic resolves as it does in bb. A choice made in Settings always wins.
