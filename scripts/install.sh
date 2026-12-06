#!/usr/bin/env bash
# Compila e instala o clipr para o usuario atual (~/.local).
# Depois, abra o clipr pelo menu e ligue o replay no botao ao lado da logo.
set -euo pipefail

cd "$(dirname "$0")/.."
if ! command -v cargo >/dev/null; then
    echo "Rust (cargo) is missing. Install it from https://rustup.rs and run this again." >&2
    exit 1
fi
cargo build --release

bin="$HOME/.local/bin"
share="$HOME/.local/share"
install -Dm755 target/release/clipr "$bin/clipr"
# A janela agora e o proprio clipr (sem argumentos).
rm -f "$bin/clipr-ui"
install -Dm644 assets/confirm.mp3 "$share/clipr/confirm.mp3"
install -Dm644 assets/clipr.svg "$share/icons/hicolor/scalable/apps/clipr.svg"
install -Dm644 assets/clipr.png "$share/icons/hicolor/256x256/apps/clipr.png"

mkdir -p "$share/applications"
cat > "$share/applications/clipr.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=clipr
GenericName=Game clips
Comment=Game replay with a shortcut to save clips
Exec=$bin/clipr
Icon=clipr
Terminal=false
Categories=AudioVideo;Recorder;
StartupWMClass=clipr
EOF

gtk-update-icon-cache -t "$share/icons/hicolor" >/dev/null 2>&1 || true
update-desktop-database "$share/applications" >/dev/null 2>&1 || true

# Se o replay ja estava ligado, reinicia com o binario novo.
if systemctl --user is-enabled --quiet clipr-replay.service 2>/dev/null; then
    systemctl --user restart clipr-replay.service || true
fi

echo "clipr installed in $bin."
