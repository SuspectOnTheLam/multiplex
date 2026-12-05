Open your bb from a phone or another computer. Once this bb is signed in to your bb account, it answers at `https://<handle>.api.multiplex.build` for anyone signed in to your multiplex.build account.

## What you get

- Remote access to the full bb app through a tunnel. Your bb makes an outbound connection, so you do not open ports or change your router.
- Port shares. Publish a local HTTP server, such as a dev server, at a share URL. The link opens from any device with your session.
- Pairing for the bb mobile app with a QR code or a one-time code.
- A bb connect section in Settings, with the connection state and the remote URL.
- A bb connect row in the first-run setup guide. Set up signs this bb in, and once bb connect is on the row shows a code to pair the bb mobile app.

## How it works

Remote access uses the bb account plugin. Sign in from the setup guide, Settings → bb connect, Settings → bb account, or `bb account login`. Starting a sign-in in bb opens multiplex.build in your browser. A pairing code from the multiplex.build dashboard also works: paste it in Settings or run `bb connect --code <code>`. Remote access starts as soon as the account is signed in, and connects with the server credential bb account holds. The plugin reconnects after a drop, and signs out if multiplex.build no longer accepts the credential.

`bb connect off`, or the Remote access switch in the plugin settings, turns remote access off and keeps this bb signed in; `bb connect on` turns it back on. `bb account logout` forgets the pairing. Disable the plugin to cut all remote access at once.

## For agents

When you view bb remotely, agents are told to share servers with `bb connect expose <port>`. A localhost link would not open. The `share-server-links` skill explains the flow. Other commands: `bb connect status`, `bb connect unexpose <port>`, `bb connect shares`, `bb connect servers`, and `bb connect machine-code`.

## Requirements

A multiplex.build account and the bb account plugin. Share links open only for viewers with your multiplex.build session; they are not public. Mobile pairing is available under Mobile → Add mobile device.
