# Linear (`mx-linear`)

Linear issues inside Multiplex, connected with a personal API key. You can
browse and search your issues, mention them in a chat, start a workspace from
one, see the linked issue on that workspace, and have the workspace's pull
request linked back to the issue.

OAuth sign-in is planned. Until it lands, the plugin uses a personal API key
only.

## Connecting

Open the plugin's settings page (Settings, Plugins, Linear). The **Linear
account** section has:

- a password field to paste a key and **Connect**. The plugin checks the key
  with a `viewer` query before it stores it, so a key Linear refuses is never
  saved;
- **Test connection**, which asks Linear again and shows who the key belongs
  to;
- **Remove key**, which deletes the stored key.

Create the key in Linear under Settings, Account, Security & access.

The key is not an ordinary plugin setting, so the generic settings form does
not show a second field for it and there is no way to store it without the
check above. The plugin keeps it in a `0600` file,
`<dataDir>/plugins/mx-linear/files/linear-api-key`, in the plugin's own `0700`
folder: never in the database and never sent to the app; the settings page
only learns whether a key is stored and whom it belongs to. bb backs that
folder up with the plugin's other data before an update and deletes it when
the plugin is uninstalled. The key is only sent to
`https://api.linear.app/graphql`, from the server side, and it never appears in
logs or error messages.

Other settings:

| Setting                     | Default                 | What it does                                                                                                                                                                                                        |
| --------------------------- | ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Link work back to the issue | Attach the pull request | `attachment`: once a linked workspace has a pull request, add it to the issue as a link attachment. `comment`: post a comment with the branch name and another with the pull request. `off`: never write to Linear. |
| Default project             | none                    | Where `bb linear start` puts the workspace when no `--project` is given.                                                                                                                                            |

## Issues page

The **Linear** page (`/plugins/mx-linear/issues`, also in the command palette
as "Linear: open my issues") lists issues on the left:

- **Assigned**: assigned to you and not completed or canceled;
- **In progress**: assigned to you and in a started state;
- **All**: every issue, most useful with a search.

The search box matches titles and descriptions. Typing an identifier such as
`ENG-123` opens that issue directly. Rows with a workspace show a folder icon.

Selecting an issue shows its state, team, assignee, labels, description and
comments, the workspaces started from it, and three actions:

- **Start workspace** opens a short form with a project picker and the first
  message, already filled in with the issue's title, link and description.
  The thread is titled `<IDENTIFIER> <title>`. bb names a workspace branch
  after the thread title, so the branch starts with the lowercase identifier
  (for example `eng-123-fix-login-redirect-<thread id>`), which lets Linear's
  Git integration match it to the issue. The new thread is linked to the
  issue and carries it in its plugin metadata (`linearIssue`).
- **Draft in new chat** opens the new-thread composer with the issue as a
  mention, so you can edit the message before sending. bb titles that thread
  itself, so its branch is not named from the identifier.
- **Open in Linear**.

## In chats

- `#` (and `@` after two characters) suggests Linear issues in every
  composer. With an empty `#` query it lists your open assigned issues. A
  picked issue reaches the agent as markdown with the title, state, link,
  description and comments.
- The composer `+` menu has **Link Linear issue…**, and **Mod+I** runs the
  same picker. Picking an issue inserts the mention; in an existing thread it
  also links the issue to that thread.
- A linked issue shows on the workspace: in the context row above the
  composer, in the thread context card, and in the Info tab. Its menu has
  Open in Linear, Copy link, **Link pull request to issue** (runs the link-back
  now) and Unlink issue.

## Linking back

When a linked thread goes idle, the plugin reads the workspace's branch and
asks `bb--github-pr-status` for its pull request. Depending on the setting it
adds the pull request as an attachment (`attachmentLinkURL`) or posts comments
(`commentCreate`). Each branch and pull request URL is written once per
thread; the plugin remembers what it posted. Without a pull request nothing is
written in attachment mode.

## CLI

```
bb linear status [--json]
bb linear issues [--scope assigned|active|all] [--query TEXT] [--limit N] [--json]
bb linear issue ENG-123 [--json]
bb linear start ENG-123 [--project PROJECT_ID] [--json]
```

## RPC

`contract.ts` declares the plugin's RPC methods: `status`, `connect`, `test`,
`disconnect`, `issues`, `issue`, `startWorkspace`, `threadIssue`, `links`,
`linkThread`, `unlinkThread` and `linkBack`. Other plugins (for example the
workspace source chooser) can call `issues` and `startWorkspace` through
`bb.sdk.plugins.callRpc`.

## Not done yet

- OAuth sign-in, and a `multiplex://` link that starts a workspace from an
  issue: both wait for the app URL-scheme router.
- An Issues tab in the new-workspace source chooser and a Linear row on the
  account page: those belong to `mx-workspace` and `bb-account`, which can
  call this plugin's RPCs.

## Tests

Tests never call Linear. `testing/fake-linear.ts` is an in-memory GraphQL
fake, passed in as `fetch` or installed with `vi.stubGlobal("fetch", …)`.

```
pnpm --filter bb-plugin-mx-linear test
```
