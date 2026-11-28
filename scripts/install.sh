#!/bin/sh
# Install or update isoline from this repository, even while `isoline mcp`,
# `isoline lsp` or the editor is running (#157).
#
#   scripts/install.sh [--root DIR] [--no-editor] [CARGO_ARGS...]
#
# On Windows (Git Bash, MSYS2, Cygwin) a running .exe cannot be overwritten,
# so a plain `cargo install` fails with "Access is denied" while an MCP
# client, VS Code or the editor runs isoline. It can be renamed: this script
# moves the installed binaries aside to <name>.old-<unix seconds> first, and
# isoline deletes those leftovers the next time it starts after they exit.
# Elsewhere `cargo install` replaces a running binary without trouble, so the
# script only runs it (set ISOLINE_INSTALL_ASIDE=1 to move them aside anyway).
# If cargo fails, the old binaries are put back.
#
# --root DIR     install under DIR, like `cargo install --root` (sets
#                CARGO_INSTALL_ROOT); by default $CARGO_INSTALL_ROOT, else
#                $CARGO_HOME, else ~/.cargo
# --no-editor    install only `isoline`, not `isoline-editor`
# CARGO_ARGS     passed on to `cargo install` (--locked, --debug, ...)
set -eu

repo=$(cd "$(dirname "$0")/.." && pwd)
# The cargo to run: tests put a stand-in here.
cargo=${ISOLINE_INSTALL_CARGO:-cargo}
editor=1
while [ $# -gt 0 ]; do
    case $1 in
        --root) CARGO_INSTALL_ROOT=$2; export CARGO_INSTALL_ROOT; shift 2 ;;
        --root=*) CARGO_INSTALL_ROOT=${1#--root=}; export CARGO_INSTALL_ROOT; shift ;;
        --no-editor) editor=0; shift ;;
        *) break ;;
    esac
done
if [ -n "${CARGO_INSTALL_ROOT:-}" ]; then
    bin=$CARGO_INSTALL_ROOT/bin
elif [ -n "${CARGO_HOME:-}" ]; then
    bin=$CARGO_HOME/bin
else
    bin=$HOME/.cargo/bin
fi

case $(uname -s) in
    MINGW* | MSYS* | CYGWIN*) suffix=.exe; aside=1 ;;
    *) suffix=; aside=${ISOLINE_INSTALL_ASIDE:-0} ;;
esac

ts=$(date +%s)
moved=
restore() {
    for n in $moved; do
        [ -e "$bin/$n" ] || mv "$bin/$n.old-$ts" "$bin/$n"
    done
}
if [ "$aside" = 1 ]; then
    for n in "isoline$suffix" "isoline-editor$suffix"; do
        # Leftovers from an earlier update that nothing runs any more.
        for old in "$bin/$n".old-*; do
            if [ -f "$old" ]; then rm -f "$old" 2>/dev/null || true; fi
        done
        # Only the binaries this run replaces.
        if [ "$editor" = 0 ] && [ "$n" = "isoline-editor$suffix" ]; then continue; fi
        [ -f "$bin/$n" ] || continue
        if ! mv "$bin/$n" "$bin/$n.old-$ts"; then
            echo "error: could not move $bin/$n aside" >&2
            restore
            exit 1
        fi
        echo "  moved aside  $bin/$n.old-$ts"
        moved="$moved $n"
    done
fi

crates=isoline-cli
[ "$editor" = 1 ] && crates="$crates isoline-editor"
for c in $crates; do
    if ! "$cargo" install --path "$repo/crates/$c" "$@"; then
        restore
        echo "error: cargo install --path $repo/crates/$c failed; the old binaries are back in place" >&2
        exit 1
    fi
done
for n in $moved; do
    old=$bin/$n.old-$ts
    [ -e "$old" ] || continue
    rm -f "$old" 2>/dev/null || true
    if [ -e "$old" ]; then
        echo "       in use  $old (deleted the next time isoline starts after it exits)"
    fi
done
echo "    installed  $bin"
# (rm may delete a copy that still runs, so say it whenever one moved.)
if [ -n "$moved" ]; then
    echo "         next  reconnect MCP clients (Claude Code: /mcp, then reconnect isoline),"
    echo "               restart the language server and reopen the editor to use the new version"
fi
