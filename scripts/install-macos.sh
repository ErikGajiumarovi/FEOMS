#!/bin/bash
set -euo pipefail

fail() {
  printf 'FEOMS installer: %s\n' "$*" >&2
  exit 1
}

download() {
  curl --disable --fail --silent --show-error --location \
    --proto '=https' --proto-redir '=https' --retry 3 "$@"
}

bundle_value() {
  /usr/libexec/PlistBuddy -c "Print :$2" "$1/Contents/Info.plist"
}

[[ "$(uname -s)" == Darwin && "$(sysctl -n hw.optional.arm64 2>/dev/null)" == 1 ]] ||
  fail 'This installer requires a Mac with Apple silicon.'

releases=https://github.com/ErikGajiumarovi/FEOMS/releases
archive=FEOMS-macos-arm64.zip
bundle_id=app.feoms.player
version_pattern='^[0-9]+\.[0-9]+\.[0-9]+$'
release_url=$(download --head --output /dev/null --write-out '%{url_effective}' "$releases/latest") ||
  fail 'Could not look up the latest FEOMS release on GitHub.'
tag=${release_url#"$releases/tag/"}
version=${tag#v}
[[ "$release_url" == "$releases/tag/v"* && "$version" =~ $version_pattern ]] ||
  fail "No stable versioned FEOMS release found at $releases."

app_dir="$HOME/Applications"
destination="$app_dir/FEOMS.app"
work_dir="$app_dir/.feoms-install"
staged_app="$work_dir/unpacked/FEOMS.app"
backup="$work_dir/previous/FEOMS.app"
staged_identity=''
installed=false
umask 077
mkdir -p "$app_dir"
mkdir "$work_dir" 2>/dev/null ||
  fail "Could not create $work_dir. If a previous installer was interrupted, check for a backup at $backup before removing the staging directory and retrying."

cleanup() {
  local status=$?
  if [[ "$installed" == false ]]; then
    if [[ -n "$staged_identity" && ! -L "$destination" &&
      "$(stat -f '%d:%i' "$destination" 2>/dev/null)" == "$staged_identity" ]]; then
      mv -n "$destination" "$work_dir/unpacked/" || true
    fi
    if [[ -d "$backup" && ! -e "$destination" && ! -L "$destination" ]]; then
      mv -n "$backup" "$app_dir/" || true
    fi
    if [[ -d "$backup" ]]; then
      printf 'FEOMS installer: The previous application is available at %s.\n' "$backup" >&2
      exit 1
    fi
  fi
  rm -rf "$work_dir"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

download --output "$work_dir/SHA256SUMS" "$releases/download/$tag/SHA256SUMS" ||
  fail "Could not download SHA256SUMS for $tag."
expected=$(awk -v archive="$archive" '$2 == archive {print $1}' "$work_dir/SHA256SUMS")
[[ "$expected" =~ ^[0-9a-f]{64}$ ]] || fail "Invalid SHA-256 entry for $archive in $tag."

printf 'Downloading FEOMS %s…\n' "$version"
download --output "$work_dir/$archive" "$releases/download/$tag/$archive" ||
  fail "Could not download $archive for $tag."
actual=$(/usr/bin/shasum -a 256 < "$work_dir/$archive")
[[ "${actual%% *}" == "$expected" ]] || fail "SHA-256 verification failed for $archive."

/usr/bin/ditto -x -k "$work_dir/$archive" "$work_dir/unpacked" ||
  fail "Could not extract $archive."
[[ ! -L "$staged_app" &&
  -x "$staged_app/Contents/MacOS/feoms" &&
  -x "$staged_app/Contents/MacOS/feoms-mcp" &&
  "$(bundle_value "$staged_app" CFBundleIdentifier)" == "$bundle_id" &&
  "$(bundle_value "$staged_app" CFBundleShortVersionString)" == "$version" ]] ||
  fail "The archive does not contain the expected FEOMS $version application."
/usr/bin/codesign --verify --deep --strict "$staged_app" ||
  fail 'The application code signature failed verification.'
staged_identity=$(stat -f '%d:%i' "$staged_app")

if pgrep -u "$(id -u)" -x feoms >/dev/null; then
  fail 'Quit FEOMS and run the installer again.'
fi
[[ ! -L "$destination" ]] || fail "Refusing to replace the symbolic link at $destination."
if [[ -e "$destination" ]]; then
  [[ -d "$destination" && "$(bundle_value "$destination" CFBundleIdentifier 2>/dev/null)" == "$bundle_id" ]] ||
    fail "Refusing to replace an unrecognized application at $destination."
  current_version=$(bundle_value "$destination" CFBundleShortVersionString 2>/dev/null) ||
    fail "Could not read the version of $destination."
  [[ "$current_version" =~ $version_pattern ]] ||
    fail "Could not compare installed version $current_version with $version."
  newest=$(printf '%s\n' "$version" "$current_version" | sort -V | tail -n 1)
  [[ "$newest" == "$version" ]] ||
    fail "Installed FEOMS $current_version is newer than GitHub release $version."

  mkdir "$work_dir/previous"
  mv "$destination" "$work_dir/previous/"
fi
if ! mv -n "$staged_app" "$app_dir/" ||
  [[ "$(stat -f '%d:%i' "$destination" 2>/dev/null)" != "$staged_identity" ]] ||
  ! /usr/bin/codesign --verify --deep --strict "$destination"; then
  fail "Could not install the application at $destination."
fi
installed=true
printf 'Installed FEOMS %s at %s\n' "$version" "$destination"
