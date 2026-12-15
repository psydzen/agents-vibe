# Session profiles

[Back to overview](../README.md)

Run different Codex or Claude Code accounts in separate terminals, with a persistent
profile for each account.

## Launch and map accounts

```bash
agents-vibe run 2                       # launch the provider that owns account 2
agents-vibe run work -- --resume        # pass arguments to the selected CLI
agents-vibe run 2 --require-session     # refuse a plain default-login launch
agents-vibe map 2 ~/work/client         # use account 2 in this directory tree
agents-vibe run claude                  # use this provider's nearest directory mapping
agents-vibe unmap ~/work/client claude  # remove one provider's mapping
agents-vibe unmap ~/work/client         # remove both providers' mappings
eval "$(agents-vibe env 2)"             # pin this shell without starting the CLI
eval "$(agents-vibe env claude --unset)" # unpin one provider
eval "$(agents-vibe env --unset)"        # unpin both (--shell fish|pwsh also supported)
```

Each account has a persistent profile under `~/.agents-vibe/sessions/`. Codex uses
`CODEX_HOME`; Claude Code uses `CLAUDE_CONFIG_DIR` and a separate macOS Keychain
item. An account number or alias selects its provider. A directory can map one
account per provider; when both apply, pass `codex`, `claude`, or an account.

## Shared settings and history

Agents Vibe merges updates from the base `config.toml` (Codex) or `settings.json`
(Claude Code) into each profile at launch. The profile keeps its own edits. If
both files change the same setting, the profile value takes precedence and the
launch reports the key. Codex shares `AGENTS.md`, `hooks.json`, `prompts/`,
`skills/`, and queue databases from its base home. Claude Code shares
`keybindings.json`, `CLAUDE.md`, `skills/`, `commands/`, and `agents/` from its
base home. Claude Code installs missing user-scoped plugins into the profile.
Use `agents-vibe doctor` to check shared links, settings snapshots, and missing
Claude plugins. `--no-share` skips configuration merging and plugin installation
and removes the managed customization links.

History stays separate by default. On macOS and Linux, `--share-history` imports
existing Codex rollouts and indexes into the base home before linking them.
It leaves a backup of the original profile history. If two rollouts occupy
the same path and differ, the import stops at that file and preserves both copies.
For Claude Code, existing transcripts and prompt history are merged before
linking `projects/` and `history.jsonl`. History sharing works independently
of `--no-share`.

Once linked, history stays shared: later launches without `--share-history`
keep the links. Resuming a conversation (`--resume`, `--continue` for Claude
Code, `resume` for Codex) shares history on its own, so another account finds
the conversation. `--no-share-history` restores per-account history. A profile
with its own history is merged only when no session runs in it; agents-vibe
ignores PID records whose PID now belongs to a process that started later.

Codex lists threads for `codex resume` and `--last` from `state_5.sqlite`, not
from `sessions/`, so shared Codex history also links `state_5.sqlite` and
`thread_history_1.sqlite`. Before linking, agents-vibe adds the profile's rows
to the base databases and keeps the profile copy, with its WAL files, as
`.own`. A profile database at another schema version stays in the profile.

`agents-vibe run --rotate codex` and `agents-vibe run --rotate claude` share
history automatically. When the provider records a usage limit, Agents Vibe
holds that account out of rotation until reset and resumes the same conversation
on the next eligible account. You can also select the starting account by number
or alias. Add `--json` to write rotation events as JSONL to stderr in the same
schema that `agents-vibe auto --json` uses. `agents-vibe list` displays the limit
hold, and JSON account rows include `limitedUntil` while the hold is active.

## Login and profile lifecycle

Like cswap, selecting the active default login without a preset provider home
launches the CLI directly. For Codex, `--share-history` prepares the isolated
profile so its existing history can be imported. `--require-session` refuses
the direct launch. Isolated
Claude sessions require an OAuth login or setup token; managed API keys are not
supported. Authentication override variables are removed for an isolated launch.

Claude Code owns token refresh while its profile is running. agents-vibe reads rotated
profile credentials before later usage, refresh, switching, and launch commands;
Windows also captures them after the child exits. A running profile cannot be
switched into the default login, removed, or moved. Unreadable credentials or PID
records block those operations until they can be checked. If `/login` changes a
profile's identity, save that login separately before reusing its original slot.
`run` reserves the profile before the CLI starts and waits for any in-flight
credential refresh. `env` only prepares the profile and prints shell commands;
it does not reserve the shell. After a direct CLI launch, ownership checks depend
on the CLI's PID records. Prefer `run` when other commands can change the account.
Saving a new login invalidates the old profile credentials after its sessions
close. `purge` also refuses running profiles and removes their managed Keychain items.
