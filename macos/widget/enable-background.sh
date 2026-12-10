#!/bin/bash
set -euo pipefail

label=local.agents-vibe.usage.refresh
domain="gui/$(id -u)"
program="$HOME/Applications/Agents Vibe Usage.app/Contents/MacOS/UsageApp"
dir="$HOME/Library/LaunchAgents"
plist="$dir/$label.plist"
[[ -x "$program" ]] || { echo "Install Agents Vibe Usage in ~/Applications first." >&2; exit 1; }

mkdir -p "$dir"
staged=$(mktemp "$dir/.$label.XXXXXX")
trap 'rm -f "$staged"' EXIT
plutil -create xml1 "$staged"
plutil -insert Label -string "$label" "$staged"
plutil -insert ProgramArguments -json '[]' "$staged"
plutil -insert ProgramArguments.0 -string "$program" "$staged"
plutil -insert ProgramArguments.1 -string '--background-refresh' "$staged"
plutil -insert RunAtLoad -bool true "$staged"
plutil -insert StartInterval -integer 180 "$staged"
plutil -insert WatchPaths -json '[]' "$staged"
roster_home=$(launchctl getenv AGENTS_VIBE_HOME || true)
plutil -insert WatchPaths.0 -string "${roster_home:-$HOME/.agents-vibe}/sequence.json" "$staged"
plutil -lint -s "$staged"
mv -f "$staged" "$plist"

if launchctl print "$domain/$label" >/dev/null 2>&1; then
    launchctl bootout "$domain/$label"
fi
launchctl bootstrap "$domain" "$plist"
echo "Enabled background usage refresh."
