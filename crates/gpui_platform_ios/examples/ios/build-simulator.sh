#!/usr/bin/env bash

set -euo pipefail

# Pass `hosted` first to build the UIKit application that hosts GPUI views instead.
example=ios
if [[ "${1:-}" == hosted ]]; then
    example=hosted
    shift
fi
repository_root="$(git rev-parse --show-toplevel)"
example_directory="$repository_root/crates/gpui_platform_ios/examples/ios"
target_directory="${CARGO_TARGET_DIR:-"$repository_root/target"}"
if [[ "$target_directory" != /* ]]; then
    target_directory="$repository_root/$target_directory"
fi
app_directory="$target_directory/gpui-ios-example/GPUIIosExample.app"

cd "$repository_root"
mkdir -p "$target_directory"
build_output="$(mktemp "$target_directory/gpui-ios-build.XXXXXX")"
trap 'rm -f "$build_output"' EXIT

# Corgi does not currently support iOS targets. Extra arguments are passed to Cargo.
IPHONEOS_DEPLOYMENT_TARGET=15.0 \
    cargo build -p gpui_platform_ios --example "$example" --target aarch64-apple-ios-sim \
    --message-format=json-render-diagnostics "$@" > "$build_output"

executable="$(python3 - "$build_output" "$example" <<'PY'
import json
import sys

with open(sys.argv[1]) as output:
    executables = [
        event["executable"]
        for event in map(json.loads, output)
        if event.get("reason") == "compiler-artifact"
        and event.get("target", {}).get("name") == sys.argv[2]
        and "example" in event.get("target", {}).get("kind", [])
        and event.get("executable")
    ]
if len(executables) != 1:
    sys.exit(f"Expected one {sys.argv[2]} example executable in Cargo's build output")
print(executables[0])
PY
)"
mkdir -p "$app_directory"
cp "$executable" "$app_directory/gpui_ios_example"
cp "$example_directory/app/Info.plist" "$app_directory/Info.plist"
if [[ "$example" == hosted ]]; then
    scene_delegate=UIApplicationSceneManifest.UISceneConfigurations.UIWindowSceneSessionRoleApplication.0.UISceneDelegateClassName
    plutil -replace CFBundleIdentifier -string dev.zed.gpui-ios-hosted-example "$app_directory/Info.plist"
    plutil -replace "$scene_delegate" -string HostedExampleSceneDelegate "$app_directory/Info.plist"
fi
codesign --force --sign - "$app_directory"
printf 'Built simulator app: %s\n' "$app_directory"
