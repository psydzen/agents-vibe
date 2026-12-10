#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")"
out=../../target/macos-widget
app="$out/Agents Vibe Usage.app"
widget="$app/Contents/PlugIns/UsageWidget.appex"
mkdir -p "$app/Contents/MacOS" "$widget/Contents/MacOS" "$out/modules"

bundle_info() {
    local dir=$1 id=$2 exe=$3 type=$4
    cat > "$dir/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$id</string>
<key>CFBundleExecutable</key><string>$exe</string>
<key>CFBundleName</key><string>Agents Vibe Usage</string>
<key>CFBundleDisplayName</key><string>Agents Vibe Usage</string>
<key>CFBundleSupportedPlatforms</key><array><string>MacOSX</string></array>
<key>CFBundlePackageType</key><string>$type</string>
<key>CFBundleVersion</key><string>8</string>
<key>CFBundleShortVersionString</key><string>1.2.1</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
</dict></plist>
PLIST
}

bundle_info "$app" local.agents-vibe.usage UsageApp APPL
bundle_info "$widget" local.agents-vibe.usage.widget UsageWidget 'XPC!'
plutil -insert NSExtension -xml '<dict><key>NSExtensionPointIdentifier</key><string>com.apple.widgetkit-extension</string></dict>' "$widget/Contents/Info.plist"

flags=(-parse-as-library -O -target "$(uname -m)-apple-macosx14.0" -module-cache-path "$out/modules")
xcrun swiftc -parse-as-library -module-cache-path "$out/modules" Usage.swift UsageChecks.swift -o "$out/check-usage"
"$out/check-usage"
xcrun swiftc "${flags[@]}" Usage.swift App.swift -o "$app/Contents/MacOS/UsageApp"
# Foundation must establish the extension's XPC session before WidgetKit starts.
xcrun swiftc "${flags[@]}" -application-extension -Xlinker -e -Xlinker _NSExtensionMain \
    Usage.swift Widget.swift -o "$widget/Contents/MacOS/UsageWidget"

codesign --force --sign "${CODE_SIGN_IDENTITY:--}" --entitlements Widget.entitlements "$widget"
codesign --force --sign "${CODE_SIGN_IDENTITY:--}" "$app"
codesign --verify --deep --strict "$app"
echo "Built target/macos-widget/Agents Vibe Usage.app"
