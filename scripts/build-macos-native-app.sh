#!/bin/sh
set -eu

repo_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
helper_dir="$repo_dir/macos-native-helper"
configuration=${1:-release}
app_dir="$repo_dir/target/$configuration/AliceComputerNative.app"

swift build --package-path "$helper_dir" -c "$configuration"
binary="$(swift build --package-path "$helper_dir" -c "$configuration" --show-bin-path)/alice-computer-native"

mkdir -p "$app_dir/Contents/MacOS" "$app_dir/Contents/Resources"
cp "$binary" "$app_dir/Contents/MacOS/alice-computer-native"
chmod 755 "$app_dir/Contents/MacOS/alice-computer-native"
cp "$helper_dir/Resources/Info.plist" "$app_dir/Contents/Info.plist"

codesign --force --sign - --requirements "$helper_dir/Resources/designated.req" "$app_dir"
codesign --verify --strict "$app_dir"
printf '%s\n' "$app_dir"
