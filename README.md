# Riaa Userbot V2 (`ria_v2`) — Hybrid Rust Core

Rebuild modern dari **Ria Userbot** (`ria_userbot-main`) berbasis **Rust** (MTProto via `grammers-client`, HTTP/WebSocket via `axum`, database terpusat via `mongodb` + `redis`) dengan arsitektur, Web Portal, dan sistem penjualan setara **Small V2**, sambil mempertahankan 100% tampilan, branding, command, fitur PM Welcome (`pmwlcm` / `setpmwlcm`), dan kompatibilitas penuh dengan database + session client Ria lama.

---

## Ringkasan Fitur Utama

1. **Full Riaa Userbot Experience**
   - Tampilan `/start` lengkap dengan tombol inline khas Ria (`Pasang Bot`, `Ketentuan`, `Tutorial`, `Testimoni`, `Resiko`, `Katalog`, `Admin`, `Perpanjang`, `Saya`).
   - Menu `.menu` / `.help` bergaya **`Help Modules`** lengkap dengan kategori **`QuickReply`** (termasuk `.pmwlcm on/off` & `.setpmwlcm` teks atau media via Saved Messages).
   - Command seller & admin khas Ria: `/join`, `/joinpro`, `/uppro`, `/onjoin`, `/cekria`, `/pindahria`, `/riasales`, `/batal`, `/editbulan`.
   - Seluruh plugin inti Small V2 (Broadcast/Gcast, Notes/Filter + tombol URL, AFK, PM Permit, PM Welcome, Admin/Mute/Ban, Copy/Story Copy, Media Downloader, Voice Chat Sidecar, AI/Tools, Tagall, Sangmata, Clone, dll).

2. **Database MongoDB Terpusat & Non-Destruktif**
   - Seluruh bot, userbot, plugin, EXP, dan penjualan mengakses **satu koneksi MongoDB terpusat** melalui `MONGO_URI` di `.env` (tanpa hardcode kredensial di source code).
   - **100% kompatibel dengan data client Ria lama** di MongoDB Atlas (`ubot.sessions`, `bot.prem`, `bot.exp`, `bot.plan`, `bot.prefixdbbot.users` + fallback `ubot.prefix.users`, `ubot.guard`, `ubot.approv`, `ubot.welcomecek`, `bot.welcome`, `bot.welcometext`, `bot.notesbuttonsample`, dll).
   - Tidak melakukan drop database, reset collection, atau modifikasi destruktif pada session Pyrogram v2 lama (session Pyrogram v2 dibaca langsung oleh Rust MTProto decoder tanpa perlu login ulang).

3. **Web Portal Admin & Sistem Penjualan Seller**
   - Dashboard Admin (`WEB_PORT=8001` default): monitoring client online/offline/revoked, grafik pie & bar, Top 50 Command & 13 Kategori Plugin, Live Console Logs (WebSocket), manajemen seller, rolling cut-off setoran (`Sudah Setor` + 1-klik ACC Owner), koreksi durasi / auto-undo, `/pindahria` akun (kompensasi exact remaining days, tagihan Rp0), pengaturan harga paket (`Riaa` / `Riaa Pro`), export CSV, serta tombol reset penjualan khusus Owner.
   - Telegram Mini App untuk login QR/OTP (`/webapp`) & dashboard omzet seller (`/riasales`).

---

## Isolasi Penuh dari Small V2 (Aman di 1 VPS yang Sama)

`ria_v2` dirancang agar dapat berjalan berdampingan dengan Small V2 (`cilik-v2`) di VPS yang sama **tanpa bentrok port, service, direktori, atau cache**:

| Komponen | Small V2 (`cilik-v2`) | Ria V2 (`ria-v2`) |
| --- | --- | --- |
| Direktori VPS | `/opt/cilik-v2` | `/opt/ria-v2` |
| Linux User | `cilik` | `ria` |
| Systemd Services | `cilik-server`, `cilik-vc` | `ria-server`, `ria-vc` |
| CLI Helper | `sudo cilik-v2` | `sudo ria-v2` |
| Web Portal Port | `8000` | `8001` |
| VC Sidecar Port | `9001` | `9002` |
| Redis DB Index | `redis://127.0.0.1:6379/0` | `redis://127.0.0.1:6379/1` |
| Redis Prefix Key | `prefix:{uid}` | `ria:prefix:{uid}` |

---

## Konfigurasi Environment (`.env`)

Salin `.env.example` menjadi `.env` dan isi nilai asli (JANGAN commit `.env` ke git):

```bash
cp .env.example .env
nano .env
```

Pastikan variabel penting berikut sudah diisi dengan benar:
- `API_ID`, `API_HASH`, `BOT_TOKEN`, `USERNAME_BOT=riaa_userbot`
- `OWNER_ID`, `DEVS`, `ADMINS`, `LOG_SELLER`, `LOG_UBOT`
- `MONGO_URI` — koneksi MongoDB Atlas terpusat Ria
- `REDIS_URL=redis://127.0.0.1:6379/1`
- `WEB_PORT=8001`, `VC_SIDECAR_URL=http://127.0.0.1:9002`
- `WEB_ADMIN_USERNAME`, `WEB_ADMIN_PASSWORD`, `WEB_SECRET_KEY`, `WEBAPP_URL`

---

## Prosedur Migrasi Aman & Rollback (Zero Client Disruption)

> **PERINGATAN KRITIS:** Jangan pernah menjalankan **Ria lama (`ria_userbot-main`)** dan **Ria V2 (`ria_v2`)** secara bersamaan menggunakan `BOT_TOKEN` atau session userbot yang sama! Dua instance yang login ke session MTProto yang sama secara simultan dapat memicu konflik `AUTH_KEY_DUPLICATED` dari Telegram.

### 1. Backup MongoDB Sebelum Cutover
Lakukan backup penuh MongoDB Atlas terlebih dahulu (juga tersedia via `sudo ria-v2 backup`):

```bash
mongodump --uri="$MONGO_URI" --archive="/root/backup-ria-$(date +%Y%m%d-%H%M%S).gz" --gzip
```

### 2. Install & Build Ria V2 di VPS
```bash
cd /opt/ria-v2
sudo bash deploy/install_vps.sh
```

Atau build manual:
```bash
cargo build --release --bin cilik-server
```

### 3. Uji Staging (Dry-Run Aman)
1. Uji terlebih dahulu dengan **bot token staging** (atau satu akun test) sebelum cutover ke bot produksi.
2. Verifikasi:
   - `/start`, `.menu`, `.ping`, `.alive`, `.pmwlcm on`, `.setpmwlcm`
   - Web Portal di `http://<VPS_IP>:8001` (login admin, grafik, daftar client, penjualan)
   - Pembacaan data EXP, plan, prefix, dan session dari MongoDB Atlas

### 4. Cutover Produksi
1. Hentikan proses Ria lama (`ria_userbot-main`) terlebih dahulu agar tidak ada double-session.
2. Pastikan `.env` di `/opt/ria-v2/.env` sudah terisi kredensial produksi.
3. Jalankan Ria V2:
   ```bash
   sudo ria-v2 start
   sudo ria-v2 status
   sudo ria-v2 logs
   ```

### 5. Prosedur Rollback Cepat ke Ria Lama
Jika ditemukan kendala pasca cutover, rollback dapat dilakukan dalam hitungan detik tanpa kehilangan data client:
1. Hentikan Ria V2:
   ```bash
   sudo ria-v2 stop
   ```
2. Jalankan kembali service/proses `ria_userbot-main` lama seperti semula.
3. Karena Ria V2 bersifat non-destruktif terhadap seluruh collection & session string lama, client lama akan langsung kembali normal. Jika perlu restore penuh database, gunakan arsip `mongorestore --gzip --archive=...`.

---

## Pengembangan & Pengujian Lokal

```bash
# Cek kompilasi seluruh workspace Rust
cargo check --workspace

# Jalankan seluruh unit test
cargo test --workspace
```
