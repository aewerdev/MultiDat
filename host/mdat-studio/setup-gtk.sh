#!/bin/sh
# Ставит GTK4 + libadwaita (готовые сборки conda-forge) и собирает GtkSourceView 5
# в отдельный префикс, ничего не трогая в системе и Homebrew.
#   ./setup-gtk.sh            → ~/.local/mdat-gtk
#   MDAT_GTK=/путь ./setup-gtk.sh
# Нужно там, где Homebrew собирает GTK из исходников (например, Intel-Mac на
# macOS 26). На Linux проще поставить пакеты дистрибутива: libgtk-4-dev,
# libadwaita-1-dev, libgtksourceview-5-dev.
set -eu
P=${MDAT_GTK:-$HOME/.local/mdat-gtk}
GSV=5.18.0
MM=$(command -v micromamba || echo "$HOME/.local/bin/micromamba")
[ -x "$MM" ] || { echo "нужен micromamba: brew install micromamba (или https://micro.mamba.pm)"; exit 1; }
export MAMBA_ROOT_PREFIX=${MAMBA_ROOT_PREFIX:-$HOME/.local/mamba}

"$MM" create -y -p "$P" -c conda-forge \
    gtk4 libadwaita adwaita-icon-theme hicolor-icon-theme \
    glib python pkg-config meson ninja \
    libxml2 libxml2-devel pcre2 fribidi expat zlib

export PATH="$P/bin:$PATH" PKG_CONFIG="$P/bin/pkg-config" PKG_CONFIG_PATH="$P/lib/pkgconfig:$P/share/pkgconfig"
if ! pkg-config --exists gtksourceview-5; then
    T=$(mktemp -d)
    curl -sL "https://download.gnome.org/sources/gtksourceview/${GSV%.*}/gtksourceview-$GSV.tar.xz" | tar -xJ -C "$T"
    cd "$T/gtksourceview-$GSV"
    meson setup build --prefix="$P" --libdir=lib --buildtype=release --wrap-mode=nofallback \
        -Dintrospection=disabled -Dvapi=false -Ddocumentation=false -Dbuild-testsuite=false -Dsysprof=false
    ninja -C build install
    rm -rf "$T"
fi
glib-compile-schemas "$P/share/glib-2.0/schemas"
echo "готово: $(pkg-config --modversion gtk4 libadwaita-1 gtksourceview-5 | tr '\n' ' ')в $P"
