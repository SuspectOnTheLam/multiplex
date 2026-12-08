# Checkpoints

Checkpoints saves a copy of a workspace's files before and after every turn of a
chat. You can see what each turn changed, put the files back to any turn, start
a new workspace from a turn, and try a workspace's changes in the project's main
checkout ("spotlight").

## What you see

- **Under each reply.** The last reply of a turn shows how many files the turn
  changed, with lines added and removed. Hover it for the file list; click it to
  open the turn in the Checkpoints tab.
- **Checkpoints tab.** In the side panel of any chat that has a workspace. It
  lists the chat's turns, newest first. Open a turn to see its diff and its
  actions:
  - _Restore to after turn N_ puts every file back the way it was when turn N
    finished.
  - _Restore to before turn N_ puts every file back the way it was just before
    turn N started.
  - _Roll back chat_ restores the files to the end of turn N and starts a new
    chat in the same workspace that continues the conversation from there. The
    original chat is kept.
  - _Fork to new workspace_ creates a new worktree with the files from the end
    of turn N, and a new chat there that continues the conversation from that
    point. The current workspace is not touched.
- **Message menu.** The same restore, roll back and fork actions, plus "Show
  this turn's changes", are in the "…" menu of a turn's last reply.
- **Command palette.** "Show checkpoints" opens or closes the tab.

Every action asks for confirmation first. Before any restore, the current files
are saved as a safety checkpoint, and the tab offers _Undo restore_ for the most
recent one. Restores are refused while any chat in the same workspace is
working.

_Roll back chat_ and _Fork to new workspace_ continue the conversation in a new
chat, so they are only offered when the chat's agent can fork it from that
turn: agents that cannot fork at all never show them, and agents that can only
fork from the end of a conversation show them on the latest turn only. The
server checks the same thing before it changes any file. If the fork still
fails, a roll back puts the files back as they were and removes its safety
entry, and a fork to a new workspace deletes the workspace it created.

## Spotlight

Spotlight copies a workspace's changes into the project's main checkout so you
can run and try them there (for example with a dev server that only runs from
the main folder). While it runs, every change in the workspace is copied over
within a moment. _Stop spotlight_ puts the main checkout back exactly as it
was.

- It is offered for workspaces that are git worktrees of a main checkout.
- It refuses to start while the main checkout has uncommitted changes.
- If the main checkout is edited by hand while spotlight runs, syncing stops
  and the tab says so; stopping still restores it.
- If Multiplex restarts while spotlight runs, it picks the session up again
  when the server starts. If it cannot, the tab offers _Restore main checkout_.
- The main checkout's files are saved as a safety checkpoint before they are
  restored.

## How it works

Checkpoints are ordinary git commits made with a temporary index, so your
branch, `HEAD`, staged changes and stash are never touched. They are kept
under `refs/multiplex/checkpoints/<chat>/<turn>/start` and `.../end`, safety
copies under `refs/multiplex/checkpoints/<chat>/safety/<id>`, and spotlight's
under `refs/multiplex/spotlight/<id>/`. Files your `.gitignore` excludes are
not saved and are never changed by a restore. When a chat is deleted, its
checkpoint refs are removed and git can clean up the data.

The "before" checkpoint is taken in bb's `message.dispatch` hook, so it is
saved before the agent can act. The turn's exact range of thread events comes
from the `experimental_turn.started` and `experimental_turn.completed` events:
the footer goes on the last top-level reply inside that range, found by paging
backwards through the turn's events 100 at a time (the most the server returns
per request). Turns that skip the dispatch hook, such as an edited message
being sent again, are picked up when their turn starts. `thread.failed` closes a
turn that failed before it started.

The plugin has three parts:

- `host.ts` runs on the machine that holds the workspace and does the git work
  (`git.ts`, `spotlight.ts`).
- `server.ts` tracks turns, keeps the checkpoint list in the plugin's own
  database (`store.ts`, `checkpoints.ts`) and serves the app.
- `app.tsx` draws the footer, the tab, the menu actions and the confirmation
  dialog.

## Limits

- Workspaces with several repositories are only checkpointed in their main
  folder for now.
- Forking to a new workspace needs the git worktree provider on the same
  machine. The new workspace is kept until you delete it, like one you created
  yourself.
- A very large change shows only the first files in the diff view.

## Development

```sh
pnpm --filter bb-plugin-mx-checkpoints typecheck
pnpm --filter bb-plugin-mx-checkpoints lint
pnpm --filter bb-plugin-mx-checkpoints lint:type-aware
pnpm --filter bb-plugin-mx-checkpoints test
```

The git and spotlight tests run against real temporary repositories.
