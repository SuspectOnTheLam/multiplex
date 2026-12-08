# Files

Three side-panel tabs for any chat that has a workspace, plus a search
command. Everything runs on the workspace's own machine through the plugin's
host entry, so it works the same for local and remote workspaces.

## Search (Mod+Shift+F)

**Search in files** (Mod+Shift+F, rebindable in Keyboard settings) opens the
**Search** tab and focuses its field. Text selected on one line when you press
the shortcut becomes the query.

- Searches as you type (300 ms after the last key), or at once on Enter.
- **Aa** match case, **ab** whole word, **.\*** regular expression.
- The filter button shows **Files to include** and **Files to exclude**:
  comma-separated globs. A pattern without a slash matches a file or folder
  name at any depth (`*.ts`, `dist`); a pattern with a slash starts at the
  workspace root (`src/**`, `apps/web/*.tsx`); a trailing slash means a folder
  and everything in it.
- `.gitignore` is respected; **Search ignored files too** turns that off.
  `.git` is never searched, and binary files are skipped.
- Results are grouped by file, with each matching line's number and a
  highlighted preview. Clicking a line opens the file in bb's file viewer at
  that line and column; right-clicking a file offers Open, Open in editor, Add
  to chat and the copy actions.
- Limits: 2,000 matching lines in all and 200 per file (the file's header
  still shows how many it has). Files are ranked with source before lockfiles,
  minified files and build output, then files whose name contains the query,
  then shallower paths, then by path.

The host picks the fastest tool it has: **ripgrep** when `rg` is on the
machine's PATH, else **git grep** (with `--untracked`, so new files are found;
outside a git repository it runs `--no-index --exclude-standard`), else a
built-in scan (up to 20,000 files of at most 1 MB each, skipping `.git` and
`node_modules`). The tool used is shown under the field. A search stops after
20 seconds and says so.

## All files

Every file in the worktree as a tree, folders first, in natural order.

- Listing comes from one `git ls-files` call (tracked, untracked and changed
  files, 50,000 at most), or a folder walk when the workspace is not a git
  repository.
- Marks: **M** modified, **D** deleted (struck through), **U** untracked; a
  folder with changes below it gets a dot.
- The eye button adds ignored files. Ignored folders such as `node_modules`
  are listed but only read when you open them, one level at a time.
- The filter field narrows the list to paths containing the text, names first.
- Folders show 500 entries at a time, with a button for the rest.
- Open folders are remembered per workspace for the session.
- Right-click a row for Open, Open in editor, Add to chat (as an @-mention),
  Copy relative path and Copy path.

Live updates: while a tab is open, the app asks the host to watch the
workspace folder (bb's native watcher, ignoring `.git` and `node_modules`) and
renews that every minute; the host drops a watch nobody renewed for three
minutes. Changes reach the app as a realtime signal and the list reloads. When
watching is not available the tab reloads every 15 seconds instead.

## Artifacts

Files the workspace's chats produced, as a grid of cards:

- files each chat saved to its thread storage (one group per chat in the
  workspace), and
- files in the workspace's `.multiplex/artifacts` folder.

Drop files on the workspace group, or use **Import**, to copy them into
`.multiplex/artifacts` (20 files at a time, 20 MB each; a name already taken
gets a number). For an archived workspace the tab says the folder is gone and
still lists the chats' saved files.

## Settings

- **Show the All files tab** (on by default)
- **Show the Artifacts tab** (on by default)

## Ids

Plugin `mx-files`. Side-panel tabs (thread context, fixed): `search` (accepts
a target `{ query: string | null }`), `files`, `artifacts`. Commands:
`search-in-files`, `all-files`, `artifacts`. Realtime channel `files-changed`
with `{ hostId, root, rescan }`.

RPC methods (`contract.ts`), all keyed by `environmentId`; the server looks up
the environment's machine and folder and refuses archived ones: `search`,
`listFiles`, `listDirectory`, `watch`.
