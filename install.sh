#!/bin/sh
# Install the latest flare release into ~/.local/bin (override with FLARE_BIN_DIR).
#   curl -fsSL https://raw.githubusercontent.com/riz3y0/flare/main/install.sh | sh
set -eu
repo=riz3y0/flare
arch=$(uname -m)
case "$arch" in
x86_64 | aarch64) ;;
*)
    echo "flare: no prebuilt binary for $arch; build it: cargo install --git https://github.com/$repo" >&2
    exit 1
    ;;
esac
dest=${FLARE_BIN_DIR:-$HOME/.local/bin}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

url="https://github.com/$repo/releases/latest/download/flare-$arch-linux.tar.gz"
echo "Downloading $url"
curl -fsSL "$url" -o "$tmp/flare.tar.gz"
curl -fsSL "$url.sha256" -o "$tmp/flare.tar.gz.sha256"
(cd "$tmp" && sed 's/ .*/  flare.tar.gz/' flare.tar.gz.sha256 | sha256sum -c - >/dev/null) || {
    echo "flare: checksum mismatch, aborting" >&2
    exit 1
}
tar -xzf "$tmp/flare.tar.gz" -C "$tmp"
mkdir -p "$dest"
install -m755 "$tmp/flare" "$dest/flare"
echo "Installed $dest/flare"

case ":$PATH:" in *":$dest:"*) ;; *) echo "Note: $dest is not in your PATH" ;; esac
command -v wl-copy >/dev/null || echo "Note: wl-copy missing; install wl-clipboard for copying"
command -v notify-send >/dev/null || echo "Note: notify-send missing (optional; libnotify)"
echo "Now bind a key to 'flare' (select + annotate) and 'flare full' (whole screen)."
