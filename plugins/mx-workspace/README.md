# Workspaces

Multiplex's default layout. The sidebar lists **projects**, and under each
project its **workspaces**. A workspace is every chat that shares one
environment (usually a git worktree), so a second chat started in the same
worktree joins the same row instead of adding another one.

The plugin ships with Multiplex and is selected for new installs. Pick bb's
own list under **Settings → Appearance → Sidebar thread list** to get bb's
whole layout back: the header shows the chat title again and the chat tabs go
away, without disabling anything. Set **Navigation** to bb's top list or icon
rail for bb's navigation too. An install imported from bb keeps the layout it
had, including bb's default sidebar and side-panel sizes.

## Navigation

The top of the sidebar has three plain rows, then a hairline:

- **Home** returns to the thread list and the chat you last had open;
- **New workspace** opens bb's new-chat screen with a project already picked:
  the one on screen (the open chat's, or the Untitled page's workspace), else
  the project you worked in last, never "No project". When that project offers
  git worktrees, the environment is set to a new **Worktree** too, so sending
  starts a new workspace. bb checks whether worktrees are available the first
  time a project is listed and answers "not checked yet" until then, so for a
  project added a moment ago the plugin asks again (for up to 15 seconds)
  until bb has an answer; a choice you make in the meantime is kept. With no project yet it opens bb's screen as is. The row's
  shortcut (Mod+N by default, rebindable in Keyboard settings as "New
  workspace") does the same as clicking it; bb's New thread stays on
  Mod+Shift+O (Multiplex moves its desktop Mod+N default there) and is not
  shown on the row;
- **Search** opens bb's chat search (its shortcut, shown on the row);
- **More** lists everything else bb's navigation offers (Plugins, Skills,
  Automations, Marketplace and plugin pages), plus **Customize navigation**.
  It is marked as the current page while one of those pages is open, and its
  accessible name includes any badge one of them carries.

This is an ordinary navigation provider (`mx-workspace/navigation`), so bb's
**Top list** and **Rail** stay selectable under **Settings → Appearance →
Navigation**.

## Sidebar

- **Pinned** workspaces first, then **Projects**. Projects start expanded;
  a project row collapses and expands its workspaces and, collapsed, shows how
  many it holds. Hover a project for **+**, which opens the composer in that
  project, set to a new worktree like **New workspace**. Past eight workspaces a project shows **View all**; the open
  workspace stays visible either way.
- One row per workspace, titled by its first chat, newest first:
  - a glyph for its state: bb's working or waiting glyph while any of its
    chats runs; a red cross when its last turn failed (or a queued message
    could not be sent); otherwise its pull request (open, draft, merged,
    closed, or a red cross when checks fail, changes are requested, or it
    conflicts), otherwise a branch;
  - a thin bar on the left edge while it works (green, pulsing gently unless
    the system asks for reduced motion), needs you (the attention colour) or
    failed (the destructive red);
  - the title in full weight while something is unread or waiting for you,
    and quieter once read (a failed workspace too, once you have seen it);
    a long title is cut in the middle, so its end stays readable;
  - the number of chats when there is more than one;
  - lines added and removed against the merge base (`+3.1k -338`), or, with
    no changes, how long ago it was last active (`22m`, `10h`, `7d`);
  - on hover or keyboard focus, **Pin** / **Unpin** and **Archive** (archives
    every chat in the workspace, with bb's undo toast).
- Clicking a workspace reopens the chat you last had open in it. Right-click
  opens bb's chat menu for its first chat. The row's accessible name carries
  everything the row shows: the full title (also when it is cut in the
  middle), the branch, the status ("Unread thread failed", or "Last turn
  failed" once read), the pull request, the number of chats and the line
  counts ("46 lines added, 10 lines removed") or the last activity, so state is
  never shown by colour alone. The drawn pieces are hidden from screen readers
  so nothing is read twice or in fragments.
- Section labels (**Pinned**, **Projects**) use the secondary text colour at
  full strength rather than bb's faded label style, so they stay above 4.5:1
  in both variants of the Multiplex theme.

## Header and chat tabs

The chat's top strip becomes one row: the project's initial and the
workspace's name (its environment, else its branch without bb's `bb/` prefix
and thread id suffix), then a tab per chat in the workspace, then a few small
buttons. The strip uses the sidebar tone and, with the Multiplex theme, is
2.25rem tall:

- one tab per chat, oldest first, with a working glyph while it runs; the
  active tab is underlined with the theme's warm accent (the
  `--timeline-accent` token, which the Multiplex theme sets to its highlight
  colour); clicking a tab opens that chat and its close button archives it.
  A tab is as wide as its title, up to 15rem, and only narrows once the strip
  is full; past that the tabs scroll and **+** stays in view. The open chat's
  tab always stays in view: the tab row keeps room for it and scrolls to it
  when you switch chats or the window or side panel changes size. Tabs
  scrolled out of view leave a fade at that edge of the row, and the mouse
  wheel scrolls the row. When the strip runs short of room (a narrow window
  with the inspector open), the workspace name narrows first (down to
  6rem), then **Changes** drops its counts and shows only its icon, then the
  tabs narrow, and finally the workspace name is left to screen readers;
- **+** opens an **Untitled** tab: a new-chat page for the same workspace
  with bb's composer and a button per chat that adds its transcript to the
  prompt. Sending creates the chat in the same worktree;
- **Changes** (`+3.1k -338` once there are changes; a side with no lines is
  left out, so `+2` alone) opens the Git plugin's Diff tab in the side panel.
  Its accessible name ("All changes +2") always contains what it shows;
- **Run** runs the workspace's run script and shows its output in the
  inspector, which stays on the changes;
- the panel button toggles the **Workspace** inspector (also **Toggle
  workspace inspector** in the command palette).

The tabs are a real tab list: each tab is named by its chat (plus "working"
or "waiting for you" while it runs) for screen readers. Tab moves into the
list at the open chat; Left and Right (wrapping), Home and End move between
tabs, Enter or Space opens one, and Delete closes it like its close button.
The close buttons and **+** sit outside the tab list (the list owns its tabs
through `aria-owns`), so the list holds nothing but tabs; the close buttons
stay named buttons but are left out of the Tab order, since Delete does the
same. If **Thread header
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
itself; bb's own Diff and terminal tabs stay available next to it. The
**Workspace** tab has the same place in every chat, right after bb's Diff
tab: Multiplex puts a fixed tab that is added early (the inspector opening
itself) where the side panel would have put it, instead of at the end.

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
  `app.slots.experimental_threadList` (`mx-workspace/workspaces`) and bb's
  navigation through `experimental_sidebarNavigation`
  (`mx-workspace/navigation`, drawn from bb's own navigation items, so
  hidden items, badges and **Customize navigation** keep working), the header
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
  the `sidebar.threadListProvider` preference and `mx-workspace/navigation`
  for `sidebar.navigationProvider` (the server writes both once, at the first
  boot of a new database). A database that already existed, such as one
  imported from bb, gets `thread-list/thread-list` instead (or stays on
  Automatic when it has plugins of its own installed) and keeps bb's
  navigation.
- The app sizes the sidebar (260 px) and the side panel (32% of the content
  area) for this layout only while this plugin's list is the one shown; with
  bb's list, or any other, the defaults are bb's 320 px and 50%. A width you
  set by dragging is kept either way.
  Under Automatic, Multiplex ranks its own bundled plugins after bb's, so
  Automatic resolves as it does in bb. A choice made in Settings always wins.
