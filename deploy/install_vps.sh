#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# RIA V2 (Riaa Userbot V2) — Isolated VPS Installer & Manager
# Aman berdampingan dengan Small v2 (`/opt/cilik-v2`) di VPS yang sama!
#
# Perbedaan isolasi vs Small v2:
#   - Install dir : /opt/ria-v2        (Small: /opt/cilik-v2)
#   - System user : ria                (Small: cilik)
#   - Services    : ria-server, ria-vc (Small: cilik-server, cilik-vc)
#   - CLI command : sudo ria-v2        (Small: sudo cilik-v2)
#   - Web port    : 8001               (Small: 8000)
#   - VC port     : 9002               (Small: 9001)
#   - Redis DB    : /1                 (Small: /0)
# ==============================================================================

if [ "${EUID:-$(id -u)}" -ne 0 ]; then
  echo "❌ Jalankan sebagai root (pakai sudo)."
  exit 1
fi

REPO="${RIA_REPO:-faridSrydi/riav2}"
TAG="${RIA_TAG:-ria-v2-latest}"
GH_TOKEN="${GH_TOKEN:-}"
INSTALL_DIR="/opt/ria-v2"

mkdir -p "$INSTALL_DIR/bin" "$INSTALL_DIR/vc-sidecar" "$INSTALL_DIR/resources" "$INSTALL_DIR/templates"

echo "[1/7] Memeriksa paket OS (git, redis, ffmpeg, poppler-utils, fonts, python3, cloudflared)..."
apt-get update -qq
apt-get install -y -qq git redis-server ffmpeg poppler-utils fonts-dejavu-core python3 python3-venv curl ca-certificates
systemctl enable --now redis-server

if ! command -v cloudflared >/dev/null 2>&1; then
  ARCH=$(dpkg --print-architecture)
  curl -fsSL -o /tmp/cloudflared.deb "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-${ARCH}.deb"
  dpkg -i /tmp/cloudflared.deb || apt-get install -f -y -qq
  rm -f /tmp/cloudflared.deb
fi

SCRIPT_PATH="${BASH_SOURCE[0]:-}"
SRC_DIR=""
if [ -n "$SCRIPT_PATH" ] && [ -f "$SCRIPT_PATH" ]; then
  CANDIDATE="$(cd "$(dirname "$SCRIPT_PATH")/.." && pwd)"
  if [ -d "$CANDIDATE/vc-sidecar" ] && [ -d "$CANDIDATE/deploy" ]; then
    SRC_DIR="$CANDIDATE"
  fi
fi

if [ -z "$SRC_DIR" ]; then
  if [ -z "$REPO" ]; then
    echo "❌ Set RIA_REPO=owner/repo-name atau jalankan langsung dari folder ria_v2 lokal."
    exit 1
  fi
  SRC_DIR="$INSTALL_DIR/repo"
  if [ -n "$GH_TOKEN" ]; then
    CLONE_URL="https://x-access-token:${GH_TOKEN}@github.com/${REPO}.git"
  else
    CLONE_URL="https://github.com/${REPO}.git"
  fi
  if [ -d "$SRC_DIR/.git" ]; then
    git -C "$SRC_DIR" remote set-url origin "$CLONE_URL"
    git -C "$SRC_DIR" fetch --depth 1 origin main
    git -C "$SRC_DIR" reset --hard origin/main
  else
    rm -rf "$SRC_DIR"
    git clone --depth 1 "$CLONE_URL" "$SRC_DIR"
  fi
fi

echo "[2/7] Menyiapkan binary Rust RIA V2..."
if [ -f "$SRC_DIR/target/release/cilik-server" ]; then
  cp -f "$SRC_DIR/target/release/cilik-server" "$INSTALL_DIR/bin/cilik-server"
  chmod +x "$INSTALL_DIR/bin/cilik-server"
elif [ -n "$REPO" ]; then
  tmp_bin="$INSTALL_DIR/bin/cilik-server.tmp"
  rm -f "$tmp_bin"
  if [ -n "$GH_TOKEN" ]; then
    asset_url=$(curl -fsSL \
      -H "Authorization: Bearer ${GH_TOKEN}" \
      -H "Accept: application/vnd.github+json" \
      "https://api.github.com/repos/${REPO}/releases/tags/${TAG}" \
      | python3 -c 'import sys, json; data=json.load(sys.stdin); print(next((a["url"] for a in data.get("assets", []) if a.get("name")=="cilik-server"), ""))')
    curl -fsSL -H "Authorization: Bearer ${GH_TOKEN}" -H "Accept: application/octet-stream" -o "$tmp_bin" "$asset_url"
  else
    curl -fsSL -o "$tmp_bin" "https://github.com/${REPO}/releases/download/${TAG}/cilik-server"
  fi
  chmod +x "$tmp_bin"
  mv -f "$tmp_bin" "$INSTALL_DIR/bin/cilik-server"
else
  echo "⚙️ Building binary dari source lokal (cargo build --release)..."
  (cd "$SRC_DIR" && cargo build --release --bin cilik-server)
  cp -f "$SRC_DIR/target/release/cilik-server" "$INSTALL_DIR/bin/cilik-server"
  chmod +x "$INSTALL_DIR/bin/cilik-server"
fi

echo "[3/7] Membuat user non-root 'ria' & menyiapkan Python venv (ntgcalls sidecar port 9002)..."
id -u ria >/dev/null 2>&1 || useradd -r -m -s /usr/sbin/nologin ria
cp -r "$SRC_DIR/vc-sidecar/"* "$INSTALL_DIR/vc-sidecar/"
if [ ! -d "$INSTALL_DIR/vc-sidecar/.venv" ]; then
  python3 -m venv "$INSTALL_DIR/vc-sidecar/.venv"
fi
"$INSTALL_DIR/vc-sidecar/.venv/bin/pip" install -q --upgrade pip
"$INSTALL_DIR/vc-sidecar/.venv/bin/pip" install -q -r "$INSTALL_DIR/vc-sidecar/requirements.txt"

echo "[4/7] Menyalin resources (audio/font) & templates..."
[ -d "$SRC_DIR/resources" ] && cp -r "$SRC_DIR/resources/"* "$INSTALL_DIR/resources/" 2>/dev/null || true
[ -d "$SRC_DIR/templates" ] && cp -r "$SRC_DIR/templates/"* "$INSTALL_DIR/templates/" 2>/dev/null || true

echo "[5/7] Memasang systemd services (ria-vc & ria-server) dan CLI 'ria-v2'..."
cp "$SRC_DIR/deploy/ria-vc.service" /etc/systemd/system/ria-vc.service
cp "$SRC_DIR/deploy/ria-server.service" /etc/systemd/system/ria-server.service

cat >/usr/local/bin/ria-v2 <<EOF
#!/usr/bin/env bash
set -euo pipefail
REPO="\${RIA_REPO:-${REPO}}"
TAG="\${RIA_TAG:-${TAG}}"
case "\${1:-help}" in
  start)   systemctl start ria-vc ria-server ;;
  stop)    systemctl stop ria-server ria-vc ;;
  restart) systemctl restart ria-vc ria-server && echo "✅ RIA V2 di-restart!" ;;
  status)  systemctl status ria-vc ria-server --no-pager ;;
  logs)    journalctl -f -u ria-server ;;
  vclogs)  journalctl -f -u ria-vc ;;
  env)
    \${EDITOR:-nano} /opt/ria-v2/.env
    chown ria:ria /opt/ria-v2/.env
    chmod 600 /opt/ria-v2/.env
    echo "💡 Ketik 'sudo ria-v2 restart' untuk menerapkan perubahan .env."
    ;;
  update)
    if [ -n "\$REPO" ]; then
      echo "⬇️ Mengunduh binary terbaru dari \$REPO (\$TAG)..."
      if [ -n "\${GH_TOKEN:-}" ]; then
        ASSET_URL=\$(curl -fsSL -H "Authorization: Bearer \${GH_TOKEN}" -H "Accept: application/vnd.github+json" "https://api.github.com/repos/\${REPO}/releases/tags/\${TAG}" | python3 -c 'import sys,json; d=json.load(sys.stdin); print(next((a["url"] for a in d.get("assets",[]) if a.get("name")=="cilik-server"),""))')
        curl -fsSL -H "Authorization: Bearer \${GH_TOKEN}" -H "Accept: application/octet-stream" -o /opt/ria-v2/bin/cilik-server.tmp "\$ASSET_URL"
      else
        curl -fsSL -o /opt/ria-v2/bin/cilik-server.tmp "https://github.com/\${REPO}/releases/download/\${TAG}/cilik-server"
      fi
      chmod +x /opt/ria-v2/bin/cilik-server.tmp
      mv -f /opt/ria-v2/bin/cilik-server.tmp /opt/ria-v2/bin/cilik-server
      chown ria:ria /opt/ria-v2/bin/cilik-server
    elif [ -d /opt/ria-v2/repo ]; then
      echo "⚙️ Pull & rebuild binary dari /opt/ria-v2/repo..."
      git -C /opt/ria-v2/repo pull --ff-only
      (cd /opt/ria-v2/repo && cargo build --release --bin cilik-server)
      cp -f /opt/ria-v2/repo/target/release/cilik-server /opt/ria-v2/bin/cilik-server
      chown ria:ria /opt/ria-v2/bin/cilik-server
    else
      echo "❌ Set RIA_REPO=owner/repo atau simpan repo di /opt/ria-v2/repo."
      exit 1
    fi
    systemctl restart ria-vc ria-server
    echo "✅ Update selesai & RIA V2 sudah aktif kembali!"
    ;;
  *)
    echo "Penggunaan: sudo ria-v2 {start|stop|restart|status|logs|vclogs|env|update}"
    ;;
esac
EOF
chmod +x /usr/local/bin/ria-v2

echo "[6/7] Menyiapkan .env (tidak menimpa .env yang sudah ada)..."
ENV_READY=1
if [ ! -f "$INSTALL_DIR/.env" ]; then
  cp "$SRC_DIR/.env.example" "$INSTALL_DIR/.env"
  ENV_READY=0
elif grep -q "replace_with_" "$INSTALL_DIR/.env" 2>/dev/null; then
  ENV_READY=0
fi

chown -R ria:ria "$INSTALL_DIR"
chmod 600 "$INSTALL_DIR/.env"
systemctl daemon-reload
systemctl enable ria-vc.service ria-server.service

if [ "$ENV_READY" -eq 0 ]; then
  echo ""
  echo "=================================================================="
  echo "✅ Instalasi RIA V2 SELESAI!"
  echo ""
  echo "⚠️  PENTING SEBELUM MENYALAKAN RIA V2:"
  echo "   Pastikan service Ria lama (ria_bot & client_*.service) SUDAH"
  echo "   dihentikan agar tidak terjadi konflik session Telegram!"
  echo ""
  echo "Langkah selanjutnya:"
  echo "  1. sudo ria-v2 env       (isi MONGO_URI, BOT_TOKEN, API_HASH, dll.)"
  echo "  2. sudo ria-v2 restart"
  echo "  3. sudo ria-v2 logs"
  echo "=================================================================="
  exit 0
fi

echo "[7/7] Menyalakan RIA V2..."
systemctl restart ria-vc.service
systemctl restart ria-server.service
echo "✅ RIA V2 SUDAH AKTIF! Cek log: sudo ria-v2 logs"
