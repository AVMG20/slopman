#!/bin/sh
# Builds a release binary and wraps it in Slopman.app (copied to /Applications if writable).
set -e
cd "$(dirname "$0")"
cargo build --release
APP=target/Slopman.app
rm -rf "$APP" && mkdir -p "$APP/Contents/MacOS"
cp target/release/slopman "$APP/Contents/MacOS/slopman"
mkdir -p "$APP/Contents/Resources" && cp assets/icon/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Slopman</string>
  <key>CFBundleDisplayName</key><string>Slopman</string>
  <key>CFBundleIdentifier</key><string>dev.slopman.app</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleExecutable</key><string>slopman</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
</dict></plist>
PLIST
codesign --force --deep -s - "$APP" >/dev/null 2>&1
echo "Built $APP"
if [ "$1" = "--install" ]; then rm -rf /Applications/Slopman.app && cp -R "$APP" /Applications/ && /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f /Applications/Slopman.app; mdimport /Applications/Slopman.app; echo "Installed to /Applications"; fi
