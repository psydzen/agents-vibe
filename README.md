# agents-vibe

One place for your [OpenAI Codex CLI](https://github.com/openai/codex) and
[Claude Code](https://github.com/anthropics/claude-code) accounts. Save logins,
check usage, and switch accounts from your terminal or a private browser console.

[Install](#install) · [Remote Console](docs/remote-console.md) ·
[CLI guide](docs/usage.md) · [Changelog](CHANGELOG.md)

- **One roster, two providers.** Switch by name, email, or slot without logging in again.
- **Every limit in view.** Track 5-hour, 7-day, and model-specific usage, reset times, and credits.
- **Access from another device.** Check your host and confirm account switches over Tailscale.
- **Automatic Claude switching.** Move to another Claude Code account before a rate limit.
- **Separate sessions.** Run different accounts side by side and assign accounts to directories.
- **Portable accounts.** Export and import both providers, including existing `.cswap` backups.

## Remote Console

In `agents-vibe`, select **Remote Console → Start and open browser**. The browser opens
with a one-use pairing link and connects automatically. Choose **Tailscale**
to connect from another device, or run `agents-vibe serve` from the CLI.

View live quota, search accounts, inspect details, and confirm a switch from
your desktop or phone.

Choose **Paper** or **Bitmap**, with automatic system colors or manual light and
dark modes. Usage at 90% or above turns red. Credentials stay on the host.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/remote-console-paper-dark.png">
  <img src="docs/images/remote-console-paper.png" width="1040" alt="Paper Remote Console showing Codex and Claude usage, a red 96 percent warning, and four saved example accounts">
</picture>

*Paper theme with example accounts. [More screenshots and setup](docs/remote-console.md).*

Remote Console is included in **v0.9.0 and newer**. See [installation and upgrades](docs/installation.md).

## Terminal dashboard

Run `agents-vibe` for the account dashboard, or `agents-vibe watch` for a live usage monitor.
Add accounts, switch logins, and inspect limits without leaving the terminal.

<img src="docs/tui-dashboard.png" width="760" alt="agents-vibe terminal dashboard with active accounts, usage bars, reset times, and an account menu">

[Account and CLI guide](docs/usage.md) · [Live monitor screenshot](docs/usage.md#dashboard-tui)

## macOS desktop widget

On macOS 14 or later, build the widget with the Xcode Command Line Tools.
The widget gets usage from `~/Hustle/agents/bin/agents-vibe list --json --fetch-all`.
Install the CLI at that path first.

```sh
macos/widget/build.sh
mkdir -p ~/Applications
ditto "target/macos-widget/Agents Vibe Usage.app" "$HOME/Applications/Agents Vibe Usage.app"
macos/widget/enable-background.sh
open "$HOME/Applications/Agents Vibe Usage.app"
```

Control-click the desktop, choose **Edit Widgets**, search for **Agents Vibe Usage**,
and choose a size. Small and medium fit four accounts with their five-hour and
seven-day usage percentages and the time left until each window resets.
Medium also shows provider names. Large fits eight accounts.
Additional accounts rotate through in five-minute pages. Click the widget to see
the full list immediately. When a quota is unavailable, the app retries after three
minutes. A `~` before a percentage marks the CLI's last known value. Open the app
to see when it was measured.

The per-user launch agent runs at login, after roster changes (including renames), and
checks every minute for a due refresh. Healthy usage is refreshed about every
five minutes, including when the app is closed. To remove the background job, run
`launchctl bootout "gui/$(id -u)/local.agents-vibe.usage.refresh"` and delete
`~/Library/LaunchAgents/local.agents-vibe.usage.refresh.plist`.
The widget extension has read-only access to the snapshot in
`~/Library/Application Support/Agents Vibe Widget/usage.json`.
The build uses a local ad-hoc signature by default. To use your own signing identity,
set `CODE_SIGN_IDENTITY` when running the build script.

## Install

From a local checkout, run `cargo install --path . --locked` to install the code on the current branch.

Download a binary from the [releases page](https://github.com/psydzen/agents-vibe/releases),
extract it, and put `agents-vibe` on your `PATH`:

| Platform | Builds |
| --- | --- |
| macOS | Apple Silicon and Intel |
| Linux / WSL | x86_64, glibc or static musl |
| Windows | x86_64 |

Or install from source with Rust 1.90 or newer:

```bash
cargo install --git https://github.com/psydzen/agents-vibe --locked
```

Save your existing provider logins, then open the dashboard:

```bash
agents-vibe add
agents-vibe
```

See [provider setup](docs/installation.md#provider-setup),
[adding more accounts](docs/usage.md#add-more-accounts), and
[upgrade instructions](docs/installation.md#upgrade).

## Documentation

| Guide | Topics |
| --- | --- |
| [Installation](docs/installation.md) | Platform builds, provider setup, and upgrades |
| [Account and CLI guide](docs/usage.md) | Logins, switching, usage, automation, JSON, and data locations |
| [Remote Console](docs/remote-console.md) | Pairing, themes, phone access, Tailscale, and read-only mode |
| [Session profiles](docs/sessions.md) | Parallel accounts, directory mappings, and shared settings |
| [Export and migration](docs/transfers.md) | Backups, imports, and migration from claude-swap |
| [Development](docs/development.md) | Local builds, checks, release maintenance, and design notes |

## License

[MIT](LICENSE). Built on work from
[claude-swap](https://github.com/realiti4/claude-swap) and
[codex-switch](https://github.com/xjoker/codex-switch). See [NOTICE](NOTICE) for
attributions and [Origins](docs/development.md#origins) for details.
