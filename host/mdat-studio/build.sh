#!/bin/sh
# Сборка MultiDat Studio. GTK ищется в $MDAT_GTK (по умолчанию ~/.local/mdat-gtk,
# см. setup-gtk.sh), иначе — системный pkg-config. rpath на библиотеки GTK
# прописывается в бинарник (build.rs), так что запускать можно напрямую:
#   ./build.sh && ./target/release/mdat-studio [файл.c]
set -eu
cd "$(dirname "$0")"
P=${MDAT_GTK:-$HOME/.local/mdat-gtk}
if [ -x "$P/bin/pkg-config" ]; then
    export PKG_CONFIG="$P/bin/pkg-config" PKG_CONFIG_PATH="$P/lib/pkgconfig:$P/share/pkgconfig"
fi
exec cargo build --release "$@"
