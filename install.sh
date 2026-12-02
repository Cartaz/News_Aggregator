#!/usr/bin/env bash
# Idempotent installer for News Aggregator.

set -Eeuo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "${SCRIPT_DIR}"

export PATH="${HOME}/.cargo/bin:${PATH}"

if ! command -v cargo >/dev/null 2>&1; then
    echo "ERRORE: cargo/rustc non trovato. Installa Rust con rustup." >&2
    exit 1
fi

echo "=== Installazione News Aggregator ==="
echo "[1/4] Compilazione release ottimizzata..."
cargo build --release --locked

TARGET_DIR="${CARGO_TARGET_DIR:-${SCRIPT_DIR}/target}"
INSTALL_DIR="${INSTALL_DIR:-${HOME}/Programmi/news_aggregator}"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"

echo "[2/4] Installazione binario in ${INSTALL_DIR}..."
mkdir -p "${INSTALL_DIR}" "${BIN_DIR}" "${APP_DIR}" "${ICON_DIR}"
install -m 755 "${TARGET_DIR}/release/news-aggregator" "${INSTALL_DIR}/news-aggregator"
install -m 644 "${SCRIPT_DIR}/assets/icons/news-aggregator.svg" "${ICON_DIR}/news-aggregator.svg"

cat > "${BIN_DIR}/news-aggregator" <<EOF
#!/usr/bin/env bash
exec "${INSTALL_DIR}/news-aggregator" "\$@"
EOF
chmod 755 "${BIN_DIR}/news-aggregator"

echo "[3/4] Aggiornamento voce desktop ${APP_DIR}/news-aggregator.desktop..."
cat > "${APP_DIR}/news-aggregator.desktop" <<EOF
[Desktop Entry]
Version=1.5
Type=Application
Name=News Aggregator
Name[it]=News Aggregator
Name[en]=News Aggregator
Comment=Aggregatore di feed RSS/Atom in formato solo testo
Comment[it]=Aggregatore di feed RSS/Atom in formato solo testo
Comment[en]=Text-only RSS/Atom feed aggregator
Exec="${INSTALL_DIR}/news-aggregator"
Icon=news-aggregator
Terminal=false
Categories=Network;News;
StartupWMClass=news-aggregator
Keywords=rss;atom;feed;news;aggregator;
EOF

echo "[4/4] Verifica smoke..."
"${INSTALL_DIR}/news-aggregator" --bench-core >/dev/null

echo "Installazione completata."
echo "Avvio: ${BIN_DIR}/news-aggregator"
