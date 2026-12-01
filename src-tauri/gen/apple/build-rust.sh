#!/bin/sh
set -eu

if [ -f "$PROJECT_DIR/.tauri/cli-options-server.json" ] && [ "${FEOMS_DIRECT_BUILD:-0}" != 1 ]; then
    # Tauri CLI builds have their own feature and build settings.
    exec npm run -- tauri ios xcode-script -v \
        --platform "$PLATFORM_DISPLAY_NAME" --sdk-root "$SDKROOT" \
        --framework-search-paths "$FRAMEWORK_SEARCH_PATHS" \
        --header-search-paths "$HEADER_SEARCH_PATHS" \
        --gcc-preprocessor-definitions "${GCC_PREPROCESSOR_DEFINITIONS:-}" \
        --configuration "$CONFIGURATION" ${FORCE_COLOR:-} $ARCHS
fi

if [ "$PLATFORM_NAME" != iphonesimulator ]; then
    echo "Use the Tauri CLI for physical iOS device builds." >&2
    exit 1
fi

cd "$PROJECT_DIR/../.."
cargo_target_dir=${CARGO_TARGET_DIR:-"$PWD/target"}
export TAURI_IOS_PROJECT_PATH="$PROJECT_DIR"
export TAURI_IOS_APP_NAME=feoms

case "$CONFIGURATION" in
    debug) cargo_profile=debug; set -- ;;
    release) cargo_profile=release; set -- --release ;;
    *) echo "Unsupported Xcode configuration $CONFIGURATION" >&2; exit 1 ;;
esac

for arch in $ARCHS; do
    case "$arch" in
        arm64) rust_target=aarch64-apple-ios-sim ;;
        x86_64) rust_target=x86_64-apple-ios ;;
        *) echo "Unsupported iOS Simulator architecture $arch" >&2; exit 1 ;;
    esac
    cargo build --locked --lib --features tauri/custom-protocol \
        --target "$rust_target" --target-dir "$cargo_target_dir" "$@"
    archive_dir="$PROJECT_DIR/Externals/$arch/$CONFIGURATION"
    mkdir -p "$archive_dir"
    cp "$cargo_target_dir/$rust_target/$cargo_profile/libfeoms_lib.a" "$archive_dir/libapp.a"
done
