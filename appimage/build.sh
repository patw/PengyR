#!/bin/bash
# Build PengyR AppImage
# Requires: linuxdeploy + linuxdeploy-plugin-qt in appimage/tools/
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
APPIMAGE_DIR="$ROOT"
TOOLS="$APPIMAGE_DIR/tools"
APPDIR="$APPIMAGE_DIR/PengyR.AppDir"
PROJECT_ROOT="$(dirname "$ROOT")"

echo "==> Cleaning AppDir..."
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
         "$APPDIR/usr/share/applications" "$APPDIR/usr/plugins/platforms" \
         "$APPDIR/usr/lib"

# 1. Build Rust core (release)
echo "==> Building Rust core..."
cd "$PROJECT_ROOT"
cargo build --release 2>&1 | tail -3

# 2. Build GUI
echo "==> Building Qt GUI..."
cd "$PROJECT_ROOT/gui"
mkdir -p build && cd build
cmake .. -DCMAKE_BUILD_TYPE=Release 2>&1 | grep "Pengy core"
make -j$(nproc) 2>&1 | tail -3

# 3. Copy binary + assets to AppDir
echo "==> Assembling AppDir..."
cp "$PROJECT_ROOT/gui/build/pengy" "$APPDIR/usr/bin/"
cp "$APPIMAGE_DIR/pengy.desktop" "$APPDIR/usr/share/applications/"
cp "$APPIMAGE_DIR/pengy.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/"
cp "$APPIMAGE_DIR/pengy.png" "$APPDIR/pengy.png"

# 4. Copy Wayland platform plugin + libs (linuxdeploy-plugin-qt only
#    bundles XCB by default; without wayland the AppImage falls back
#    to XWayland and looks blurry on HiDPI).
#
#    IMPORTANT: a Wayland-only compositor (niri, sway, Hyprland, ...) has no
#    X server, so an AppImage that ships *only* libqxcb.so cannot start at all
#    -- Qt picks the "wayland" plugin (because WAYLAND_DISPLAY is set), can't
#    find it, and aborts. We therefore FAIL the build if the wayland plugin
#    isn't available, rather than silently shipping an unbootable AppImage.
echo "==> Bundling Wayland plugin..."
# The wayland platform plugin file name differs by Qt build: most packagers
# ship a single `libqwayland.so`, but Debian/Ubuntu Qt 6.4 (e.g. noble) split
# it into `libqwayland-egl.so` / `libqwayland-generic.so`. mglob handles both.
# Locate the Qt6 plugin and library directories instead of hardcoding one
# distribution's layout. Debian/Ubuntu put them under a multiarch triple
# (/usr/lib/x86_64-linux-gnu), Fedora and friends under /usr/lib64; qmake knows
# its own build either way, so ask it first and fall back to the usual paths.
# Without this the Wayland guard below reported missing packages on a machine
# where they were installed, because it looked in the wrong directory.
QT6_PLUGINS="${QT6_PLUGINS:-}"
if [ -z "$QT6_PLUGINS" ] && command -v qmake6 >/dev/null 2>&1; then
    QT6_PLUGINS="$(qmake6 -query QT_INSTALL_PLUGINS 2>/dev/null || true)"
fi
if [ -z "$QT6_PLUGINS" ] || [ ! -d "$QT6_PLUGINS/platforms" ]; then
    QT6_PLUGINS=""
    for candidate in /usr/lib64/qt6/plugins /usr/lib/x86_64-linux-gnu/qt6/plugins \
                     /usr/lib/qt6/plugins; do
        if [ -d "$candidate/platforms" ]; then QT6_PLUGINS="$candidate"; break; fi
    done
fi
if [ -z "$QT6_PLUGINS" ] || [ ! -d "$QT6_PLUGINS/platforms" ]; then
    echo "ERROR: could not find the Qt6 plugins directory (tried qmake6 -query" >&2
    echo "       QT_INSTALL_PLUGINS and the usual /usr/lib* locations)." >&2
    echo "       Install the qt6-base dev package, or set QT6_PLUGINS yourself." >&2
    exit 1
fi
echo "    Qt6 plugins: $QT6_PLUGINS"
# The Qt6 runtime libraries are not always the plugin dir's grandparent. Ask
# qmake, which knows its own layout, and fall back to the two shapes we have
# met: `<prefix>/lib` beside `<prefix>/plugins` (aqt, the Qt installer, which is
# what CI uses) and `<libdir>` above `<libdir>/qt6/plugins` (Debian, Fedora).
# Getting this wrong is silent: the Wayland libs are simply not copied, and the
# post-build guard then fails on a missing libQt6WaylandClient.so.6.
QT6_LIBS=""
if command -v qmake6 >/dev/null 2>&1; then
    QT6_LIBS="$(qmake6 -query QT_INSTALL_LIBS 2>/dev/null || true)"
fi
if [ -z "$QT6_LIBS" ] || [ ! -d "$QT6_LIBS" ]; then
    if [ -d "$(dirname "$QT6_PLUGINS")/lib" ]; then
        QT6_LIBS="$(dirname "$QT6_PLUGINS")/lib"
    else
        QT6_LIBS="$(dirname "$(dirname "$QT6_PLUGINS")")"
    fi
fi
echo "    Qt6 libs:    $QT6_LIBS"
mapfile -t WAYLAND_PLUGINS < <(find "$QT6_PLUGINS/platforms" -maxdepth 1 -name 'libqwayland*.so' 2>/dev/null)
if [ "${#WAYLAND_PLUGINS[@]}" -gt 0 ]; then
    cp "${WAYLAND_PLUGINS[@]}" "$APPDIR/usr/plugins/platforms/"
    echo "    bundled: $(basename -a "${WAYLAND_PLUGINS[@]}" | tr '\n' ' ')"
    # Bundle the complete Qt Wayland runtime family.  The EGL platform plugin
    # needs libQt6WaylandEglClientHwIntegration.so.6 in addition to the client
    # library.  AppImages must never resolve these Qt libraries from the host.
    for pattern in libQt6Wayland*.so.6* libwayland-client.so.0* \
                   libwayland-cursor.so.0* libxkbcommon.so.0*; do
        while IFS= read -r f; do
            cp "$f" "$APPDIR/usr/lib/"
        done < <(find "$QT6_LIBS" -maxdepth 1 -name "$pattern" 2>/dev/null)
    done
    # Copy Wayland shell-integration plugins (xdg-shell etc).
    # Without these, Qt prints "No shell integration named 'xdg-shell' found"
    # and falls back to XWayland (blurry on HiDPI).
    if [ -d "$QT6_PLUGINS/wayland-shell-integration" ]; then
        mkdir -p "$APPDIR/usr/plugins/wayland-shell-integration"
        cp -a "$QT6_PLUGINS/wayland-shell-integration/"* "$APPDIR/usr/plugins/wayland-shell-integration/"
    fi
    if [ -d "$QT6_PLUGINS/wayland-graphics-integration-client" ]; then
        mkdir -p "$APPDIR/usr/plugins/wayland-graphics-integration-client"
        cp -a "$QT6_PLUGINS/wayland-graphics-integration-client/"* "$APPDIR/usr/plugins/wayland-graphics-integration-client/"
    fi
    if [ -d "$QT6_PLUGINS/wayland-decoration-client" ]; then
        mkdir -p "$APPDIR/usr/plugins/wayland-decoration-client"
        cp -a "$QT6_PLUGINS/wayland-decoration-client/"* "$APPDIR/usr/plugins/wayland-decoration-client/"
    fi
else
    echo "ERROR: no Qt6 wayland platform plugin found under $QT6_PLUGINS/platforms (libqwayland*.so)." >&2
    echo "       The AppImage would ship xcb-only and fail to start on Wayland-only" >&2
    echo "       compositors (niri/sway/Hyprland). Install the 'qt6-wayland' + " >&2
    echo "       'libqt6waylandclient6' packages (on Debian/Ubuntu), then rebuild." >&2
    exit 1
fi

# linuxdeploy fixes RPATHs for plugins it discovers itself (such as XCB), but
# not the Wayland plugins copied above.  Patch them before linuxdeploy packages
# the AppDir, otherwise an Arch host can load its newer libQt6WaylandClient
# against this AppImage's bundled Qt Core (e.g. Qt_6.11 vs Qt 6.4).
if ! command -v patchelf >/dev/null 2>&1; then
    echo "ERROR: patchelf is required to make bundled Wayland plugins self-contained." >&2
    exit 1
fi
echo "==> Setting AppImage-local RPATHs for Wayland plugins..."
while IFS= read -r -d '' plugin; do
    patchelf --set-rpath '$ORIGIN/../../lib:$ORIGIN' "$plugin"
done < <(find "$APPDIR/usr/plugins" -type f -name '*.so' \( -path '*/platforms/libqwayland*.so' -o -path '*/wayland-shell-integration/*' -o -path '*/wayland-graphics-integration-client/*' -o -path '*/wayland-decoration-client/*' \) -print0)

# 5. Run linuxdeploy with Qt plugin
echo "==> Bundling with linuxdeploy..."
export QML_SOURCES_PATHS="$PROJECT_ROOT/gui"
export LDAI_OUTPUT="$PROJECT_ROOT/PengyR-x86_64.AppImage"

"$TOOLS/linuxdeploy-x86_64.AppImage" \
    --appdir "$APPDIR" \
    --plugin qt \
    --desktop-file "$APPDIR/usr/share/applications/pengy.desktop" \
    --icon-file "$APPDIR/usr/share/icons/hicolor/256x256/apps/pengy.png" \
    --output appimage 2>&1

# 6. Verify the final AppImage bundles the Wayland platform plugin. linuxdeploy
#    keeps $APPDIR around after --output appimage, so checking it here both
#    catches a strippage and reminds us the published artifact must ship wayland.
echo "==> Verifying Wayland plugin made it into the AppImage..."
if ! ls "$APPDIR"/usr/plugins/platforms/libqwayland*.so >/dev/null 2>&1; then
    echo "ERROR: no 'libqwayland*.so' in $APPDIR/usr/plugins/platforms." >&2
    echo "       The AppImage would fail to start on Wayland-only compositors." >&2
    exit 1
fi
if ! ls "$APPDIR"/usr/lib/libQt6WaylandClient.so.6* >/dev/null 2>&1; then
    echo "ERROR: 'libQt6WaylandClient.so.6' is missing from $APPDIR/usr/lib." >&2
    echo "       The Wayland plugin would load but fail at runtime." >&2
    exit 1
fi
# The Wayland EGL client integration is packaged differently by Qt version:
#   - Qt <= 6.4 (Debian/Ubuntu noble): a standalone shared lib,
#     libQt6WaylandEglClientHwIntegration.so.6
#   - Qt >= 6.5 (incl. 6.10): folded into a graphics-integration *plugin*,
#     wayland-graphics-integration-client/libqt-plugin-wayland-egl.so
# Accept either form -- the invariant that matters is that some bundled Wayland
# EGL backend ships with the AppImage (never resolved from the host Qt).
if ! ls "$APPDIR"/usr/lib/libQt6WaylandEglClientHwIntegration.so.6* >/dev/null 2>&1 \
   && ! ls "$APPDIR"/usr/plugins/wayland-graphics-integration-client/lib*-wayland-egl.so >/dev/null 2>&1; then
    echo "ERROR: no bundled Wayland EGL client integration found (neither" >&2
    echo "       libQt6WaylandEglClientHwIntegration.so.6 nor a wayland-graphics-integration-client" >&2
    echo "       wayland-egl plugin is present). The EGL Wayland plugin would load" >&2
    echo "       a host Qt library at runtime." >&2
    exit 1
fi
while IFS= read -r -d '' plugin; do
    if [[ "$(patchelf --print-rpath "$plugin")" != *'$ORIGIN/../../lib'* ]]; then
        echo "ERROR: Wayland plugin lacks an AppImage-local RPATH: $plugin" >&2
        exit 1
    fi
done < <(find "$APPDIR/usr/plugins" -type f -name '*.so' \( -path '*/platforms/libqwayland*.so' -o -path '*/wayland-shell-integration/*' -o -path '*/wayland-graphics-integration-client/*' -o -path '*/wayland-decoration-client/*' \) -print0)

echo ""
echo "==> Done!"
ls -lh "$PROJECT_ROOT/PengyR-x86_64.AppImage" 2>/dev/null || echo "AppImage not found, check output above"
