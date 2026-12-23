use serde_json::{json, Value};

pub struct HelpModule {
    pub slug: &'static str,
    pub title: &'static str,
    pub body_html: &'static str,
}

/// Complete 39-module v1-parity help catalog, sorted alphabetically identically to v1 `paginate_modules`.
pub const HELP_MODULES: &[HelpModule] = &[
    HelpModule {
        slug: "admin",
        title: "Admin",
        body_html: "Document for <b>Admin:</b>\n\n\
            <b>Administrator:</b>\n\
            <i>Fitur ini akan berfungsi jika kamu menjadi admin di sebuah grup, dengan fitur ini kamu bisa mute, ban, kick user dan fungsi admin lainnya.</i>",
    },
    HelpModule {
        slug: "animation",
        title: "Animation",
        body_html: "Document for <b>Animation:</b>\n\n\
            <b>Bot Animation:</b>\n\
            <i>Fitur ini merupakan fitur hiburan karena bot akan menampilkan animasi sesuai dengan perintah yang diberikan.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.p</code>  • <code>.l</code>  • <code>.hai</code>  • <code>.hay</code>\n\
            • <code>.lipkol</code>  • <code>.love</code>  • <code>.lope</code>  • <code>.sayang</code>\n\
            • <code>.cinta</code>  • <code>.dino</code>  • <code>.heli</code>  • <code>.babi</code>\n\
            • <code>.santet</code>\n\n\
            <i>Klik <b>Custom Animasi</b> di bawah untuk membuat animasi sendiri.</i>",
    },
    HelpModule {
        slug: "autoreact",
        title: "AutoReact",
        body_html: "Document for <b>AutoReact:</b>\n\n\
            <b>Auto Reaction:</b>\n\
            <i>Fitur ini berfungsi untuk memberikan reaksi emoji otomatis ke pesan dari user atau grup target.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.autoreact</code> {target} {emoji/random}\n\
            • Mengaktifkan auto-react ke user/grup target.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.delreact</code> {target}\n\
            • Menghapus target dari daftar auto-react.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.listreact</code>\n\
            • Melihat daftar auto-react aktif.",
    },
    HelpModule {
        slug: "broadcast",
        title: "Broadcast",
        body_html: "Document for <b>Broadcast:</b>\n\n\
            <b>Global Broadcasting:</b>\n\
            <i>Fitur ini berfungsi untuk mengirim pesan text / media secara global ke seluruh grup dengan satu perintah.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.gcast</code> | <code>.gikes</code> {text/reply}\n\
            • Mengirim pesan ke semua grup.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.cancelgcast</code>\n\
            • Membatalkan proses gcast yang sedang berjalan.\n\n\
            <b>Blacklist</b>\n\
            • <code>.addbl</code> — Tambah grup ini ke blacklist Gcast.\n\
            • <code>.delbl</code> — Hapus grup ini dari blacklist Gcast.\n\
            • <code>.listbl</code> — Lihat daftar blacklist Gcast.",
    },
    HelpModule {
        slug: "cilikai",
        title: "CilikAI",
        body_html: "Document for <b>CilikAI:</b>\n\n\
            <b>CilikAI Voice Assistant:</b>\n\
            <i>Asisten suara AI interaktif langsung di Obrolan Suara (OS) grup menggunakan suara Indonesia.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.cilikai on</code> — Masuk OS &amp; aktifkan CilikAI.\n\
            • <code>.cilikai ask</code> {pertanyaan} — Tanya &amp; putar jawaban suara di OS.\n\
            • <code>.cilikai off</code> — Matikan CilikAI &amp; keluar OS.",
    },
    HelpModule {
        slug: "converter",
        title: "Converter",
        body_html: "Document for <b>Converter:</b>\n\n\
            <b>Media Converter:</b>\n\
            <i>Fitur ini berfungsi untuk mengconvert dari satu jenis media ke jenis media lainnya.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.toaudio</code> | <code>.tomp3</code> — Video/voice ke audio (.mp3)\n\
            • <code>.toogg</code> | <code>.tovoice</code> — Video/audio ke voice (.ogg)\n\
            • <code>.togif</code> — Video menjadi GIF\n\
            • <code>.tosticker</code> — Foto menjadi stiker\n\
            • <code>.toimg</code> | <code>.mtoi</code> — Stiker menjadi foto\n\
            • <code>.totext</code> — Suara menjadi teks (Whisper)\n\
            • <code>.ocr</code> (pro) — Baca teks dari gambar\n\
            • <code>.imgtopdf</code> — Foto menjadi file PDF\n\
            • <code>.pdftoimg</code> — File PDF menjadi gambar",
    },
    HelpModule {
        slug: "crypto",
        title: "Crypto",
        body_html: "Document for <b>Crypto:</b>\n\n\
            <b>Crypto Currency:</b>\n\
            <i>Fitur ini berguna untuk melihat harga coin Crypto serta mengconvert mata uang Crypto.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.price</code> {coin} — Contoh: <code>.price btc</code>\n\
            • <code>.conv</code> {amount} {from} {to} — Contoh: <code>.conv 2 btc eth</code>",
    },
    HelpModule {
        slug: "downloader",
        title: "Downloader",
        body_html: "Document for <b>Downloader:</b>\n\n\
            <b>Media Downloader:</b>\n\
            <i>Fitur ini berfungsi untuk mendownload media dari TikTok, Instagram, Twitter/X, Facebook, dan YouTube.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.dl</code> {link} — Download media sosmed/YouTube.\n\
            • <code>.pic</code> {query} — Cari &amp; download gambar Pinterest.\n\
            • <code>.song</code> {judul} — Download lagu YouTube (MP3).\n\
            • <code>.vid</code> {judul} — Download video YouTube (MP4).",
    },
    HelpModule {
        slug: "fonts",
        title: "Fonts",
        body_html: "Document for <b>Fonts:</b>\n\n\
            <b>Fonts Generator:</b>\n\
            <i>Fitur ini berfungsi untuk merubah font biasa menjadi berbagai gaya font Unicode interaktif.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.font</code> {text/reply} — Generator font interaktif.",
    },
    HelpModule {
        slug: "fun",
        title: "Fun",
        body_html: "Document for <b>Fun:</b>\n\n\
            <b>Fun Fitur:</b>\n\
            <i>Fitur ini merupakan fitur hiburan untuk senang-senang.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.asupan</code> — Mengirim video asupan random.\n\
            • <code>.ayang</code> / <code>.ayang2</code> — Mencari ayang random.",
    },
    HelpModule {
        slug: "game",
        title: "Game",
        body_html: "Document for <b>Game:</b>\n\n\
            Silakan pilih game di bawah ini untuk melihat cara bermain:",
    },
    HelpModule {
        slug: "global",
        title: "Global",
        body_html: "Document for <b>Global:</b>\n\n\
            <b>Global Banned:</b>\n\
            <i>Fitur ini berfungsi untuk memblokir atau membanned user secara global di seluruh grup/channel yang di mana kamu memiliki izin admin.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.gban</code> {id/username/reply}\n\
            • Untuk banned user dari semua group chats.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.ungban</code> {id/username/reply}\n\
            • Untuk unbanned user dari semua group chats.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.listgban</code>\n\
            • Untuk melihat list user yang Terbanned.",
    },
    HelpModule {
        slug: "info",
        title: "Info",
        body_html: "Document for <b>Info:</b>\n\n\
            <b>Information:</b>\n\
            <i>Fitur ini berfungsi untuk mencari info tentang User / Grup / Channel Telegram.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.info</code> | <code>.whois</code> {id/username/reply}\n\
            • Mendapatkan info pengguna Telegram.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.id</code> {reply}\n\
            • Mengetahui ID user / grup / pesan.",
    },
    HelpModule {
        slug: "invite",
        title: "Invite",
        body_html: "Document for <b>Invite:</b>\n\n\
            <b>Invite Members:</b>\n\
            <i>Fitur ini berfungsi untuk mengundang pengguna ke dalam grup saat ini.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.invite</code> {@username1 @username2}\n\
            • Mengundang anggota ke grup Anda.",
    },
    HelpModule {
        slug: "joinleave",
        title: "JoinLeave",
        body_html: "Document for <b>JoinLeave:</b>\n\n\
            <b>Join / Leave:</b>\n\
            <i>Fitur ini berfungsi untuk bergabung atau keluar dari grup/channel.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.join</code> {username/invite link}\n\
            • Bergabung ke dalam grup/channel.\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.kickme</code> | <code>.leave</code>\n\
            • Keluar dari grup/channel saat ini.",
    },
    HelpModule {
        slug: "kalkulator",
        title: "Kalkulator",
        body_html: "Document for <b>Kalkulator:</b>\n\n\
            <b>Kalkulator:</b>\n\
            <i>Alat penghitung interaktif inline maupun langsung dari perintah teks.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.kalkulator</code> | <code>.calculator</code> | <code>.hitung</code>\n\
            • Buka kalkulator tombol interaktif (atau ketik ekspresi langsung: <code>.hitung (25+15)*3</code>).",
    },
    HelpModule {
        slug: "lock",
        title: "Lock",
        body_html: "Document for <b>Lock:</b>\n\n\
            <b>Locked Groups:</b>\n\
            <i>Fitur ini berfungsi untuk mengatur izin grup, seperti mengunci media, stiker, dan lainnya.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.lock</code> {parameter} — Mengunci izin grup.\n\
            • <code>.unlock</code> {parameter} — Membuka izin grup.\n\
            • <code>.locks</code> — Melihat status izin grup.\n\n\
            <b>Parameter:</b> <code>msg</code>, <code>media</code>, <code>stickers</code>, <code>gifs</code>, <code>games</code>, <code>inline</code>, <code>url</code>, <code>polls</code>, <code>info</code>, <code>invite</code>, <code>pin</code>, <code>all</code>",
    },
    HelpModule {
        slug: "logger",
        title: "Logger",
        body_html: "Document for <b>Logger:</b>\n\n\
            <b>Logger / Tag Mention:</b>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b> (pro)\n\
            • <code>.logs</code> {on/off} — Aktifkan notifikasi tag/mention grup.\n\
            • <code>.logdel</code> {on/off} — Simpan media timer (self-destruct) otomatis.\n\
            • <code>.setlogs</code> — Set grup ini sebagai Grup Logs.",
    },
    HelpModule {
        slug: "mentions",
        title: "Mentions",
        body_html: "Document for <b>Mentions:</b>\n\n\
            <b>Mentions / Tag:</b>\n\
            <i>Fitur ini berfungsi untuk men-TAG semua anggota grup disertai teks informasi.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.tagall</code> {text} — Tag semua anggota grup.\n\
            • <code>.canceltag</code> | <code>.batal</code> — Menghentikan proses tagall.",
    },
    HelpModule {
        slug: "misc",
        title: "Misc",
        body_html: "Document for <b>Misc:</b>\n\n\
            <b>Misc Feature:</b>\n\
            <i>Kumpulan fitur berguna untuk aktivitas kamu di Telegram.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.adzan</code> {kota} — Jadwal shalat Indonesia.\n\
            • <code>.carbon</code> [warna] {text/reply} — Carbonised code/text.\n\
            • <code>.staff</code> — Daftar owner &amp; admin grup.\n\
            • <code>.msg</code> {reply/@user} {text} — Kirim pesan rahasia inline.\n\
            • <code>.rmbg</code> {reply} — Hapus background foto.\n\
            • <code>.limit</code> — Cek limit akun ke @SpamBot.\n\
            • <code>.stats</code> — Statistik jumlah chat, grup &amp; channel.\n\
            • <code>.bon</code> {text} — Buat gambar nota/struk.\n\
            • <code>.afk</code> {alasan} / <code>.unafk</code> — Mode AFK otomatis.\n\
            • <code>.saran</code> {isi} — Kirim saran ke admin.",
    },
    HelpModule {
        slug: "notes",
        title: "Notes",
        body_html: "Document for <b>Notes:</b>\n\n\
            <b>Notes:</b>\n\
            <i>Fitur ini berfungsi untuk menyimpan catatan di Database.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.save</code> {nama} {text/reply} — Simpan note.\n\
            • <code>.get</code> {nama} — Ambil note tersimpan.\n\
            • <code>.clear</code> {nama} — Hapus note.\n\
            • <code>.notes</code> — Lihat semua daftar note.\n\n\
            <i>Lihat panduan format di</i> <code>.mdhelp</code>.",
    },
    HelpModule {
        slug: "openai",
        title: "OpenAI",
        body_html: "Document for <b>OpenAI:</b>\n\n\
            <b>OpenAI / AI Assistant:</b>\n\
            <i>Kecerdasan buatan yang membantu menjawab pertanyaan dan tugas kamu.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.ai</code> | <code>.ask</code> | <code>.openai</code> {pertanyaan/reply}\n\
            • Contoh: <code>.ai buatkan contoh kode rust sederhana</code>",
    },
    HelpModule {
        slug: "pmpermit",
        title: "Pmpermit",
        body_html: "Document for <b>Custom PmPermit:</b>\n\n\
            <b>Pesan Balasan Otomatis:</b>\n\
            <i>Melindungi PM dari spam dengan peringatan otomatis (auto-block pada peringatan 5/5).</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.pmpermit</code> {on/off} — Aktifkan / matikan PM Permit.\n\
            • <code>.ok</code> | <code>.approve</code> — Setujui user di PM.\n\
            • <code>.no</code> | <code>.disapprove</code> — Cabut persetujuan PM.",
    },
    HelpModule {
        slug: "postcontent",
        title: "PostContent",
        body_html: "Document for <b>PostContent:</b>\n\n\
            <b>Post Msg:</b>\n\
            <i>Mengirim konten/pesan ke daftar channel atau grup yang tersimpan di Database.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b> (pro)\n\
            • <code>.post</code> {text/reply} — Kirim ke semua daftar POST.\n\
            • <code>.addpost</code> {id/@username} — Tambah channel/grup ke daftar.\n\
            • <code>.delpost</code> {id/@username} — Hapus channel/grup dari daftar.\n\
            • <code>.listpost</code> — Lihat daftar channel/grup POST.",
    },
    HelpModule {
        slug: "purge",
        title: "Purge",
        body_html: "Document for <b>Purge:</b>\n\n\
            <b>Purge:</b>\n\
            <i>Menghapus pesan secara cepat (satuan maupun massal).</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.purge</code> {reply} — Hapus semua pesan dari pesan yang dibalas sampai terakhir.\n\
            • <code>.del</code> {reply} — Hapus pesan yang dibalas.",
    },
    HelpModule {
        slug: "qrcode",
        title: "QrCode",
        body_html: "Document for <b>QrCode:</b>\n\n\
            <b>QrCode:</b>\n\
            <i>Membuat gambar QR Code dari teks maupun membaca isi gambar QR Code.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.qrgen</code> {text/reply} — Ubah teks menjadi gambar QR Code.\n\
            • <code>.qrread</code> {reply foto QR} — Baca isi data dari gambar QR Code.",
    },
    HelpModule {
        slug: "quickreply",
        title: "QuickReply",
        body_html: "Document for <b>QuickReply:</b>\n\n\
            <b>QuickReply &amp; PM Welcome:</b>\n\
            <i>Fitur ini berguna untuk anda yang menjadi seller/non seller dalam berinteraksi otomatis dengan buyer/customer.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b> (pro)\n\
            • <code>.pmwlcm</code> {on/off} — Pesan sambutan PM otomatis (1x/hari per user).\n\
            • <code>.setpmwlcm</code> {text/reply} — Atur pesan sambutan (teks/media; mendukung <code>{name}</code>, <code>{username}</code>, <code>{mention}</code>, <code>{id}</code>).\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.filter</code> {kata} {balasan/reply} — Tambah filter.\n\
            • <code>.stop</code> {kata} — Hapus filter.\n\
            • <code>.filters</code> — Lihat daftar filter aktif.\n\
            • <code>.setting</code> — Atur filter &amp; notes di bot.\n\n\
            <i>Contoh fitur: <a href=\"https://t.me/katalogbottelegram\">disini</a> | Format tombol: <code>.markdownhelp</code></i>",
    },
    HelpModule {
        slug: "quotly",
        title: "Quotly",
        body_html: "Document for <b>Quotly:</b>\n\n\
            <b>Quotly:</b>\n\
            <i>Merubah pesan teks menjadi stiker kutipan (quote) bergaya Telegram.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.q</code> {reply}\n\
            • <code>.q</code> {warna} {reply}\n\n\
            <b>Warna:</b> <code>white</code>, <code>blue</code>, <code>red</code>, <code>green</code>, <code>purple</code>, <code>pink</code>, <code>grey</code>",
    },
    HelpModule {
        slug: "reminders",
        title: "Reminders",
        body_html: "Document for <b>Reminders:</b>\n\n\
            <b>Reminders:</b>\n\
            <i>Membuat pengingat pesan terjadwal langsung di Telegram.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b> (pro)\n\
            • <code>.remind</code> {waktu} {text} — Pengingat di obrolan ini.\n\
            • <code>.remindme</code> {waktu} {text} — Pengingat ke Saved Messages.\n\
            • <code>.sremind</code> / <code>.sremindme</code> — Mode silent (hapus perintah).\n\n\
            <b>Contoh:</b> <code>.remind 23:30 Tidur!</code> | <code>.remind 30m Makan!</code> | <code>.remind 5mx3 Bangun!</code>",
    },
    HelpModule {
        slug: "sangmata",
        title: "SangMata",
        body_html: "Document for <b>SangMata:</b>\n\n\
            <b>SangMata:</b>\n\
            <i>Melihat riwayat perubahan nama dan username akun Telegram seseorang.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.sg</code> {reply/user_id/@username}",
    },
    HelpModule {
        slug: "settings",
        title: "Settings",
        body_html: "Document for <b>Settings:</b>\n\n\
            <b>Pengaturan Userbot:</b>\n\
            <i>Mengatur prefix, tampilan emoji ping, dan panel setting interaktif.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.setting</code> — Buka panel pengaturan cepat interaktif.\n\
            • <code>.prefix</code> | <code>.setprefix</code> {prefix} — Ubah prefix perintah.\n\
            • <code>.ping</code> — Cek latency &amp; uptime userbot.\n\
            • <code>.alive</code> — Info status, plan &amp; masa aktif.\n\
            • <code>.setemoji</code> {pong/uptime/mention} {emoji} — Ubah custom emoji ping (Telegram Premium).",
    },
    HelpModule {
        slug: "spam",
        title: "Spam",
        body_html: "Document for <b>Spam:</b>\n\n\
            <b>Spamming:</b>\n\
            <i>Mengirim pesan teks secara berulang dengan aman.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.spam</code> {jumlah} {text} — Kirim pesan berulang (maks 30).\n\
            • <code>.dspam</code> {detik} {jumlah} {text} — Spam dengan jeda waktu (maks 50).",
    },
    HelpModule {
        slug: "sticker",
        title: "Sticker",
        body_html: "Document for <b>Sticker:</b>\n\n\
            <b>Sticker Maker:</b>\n\
            <i>Menyimpan, mengconvert, membuat, dan memodifikasi stiker Telegram.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.kang</code> {reply} [emoji] [vol] — Tambah foto/stiker ke pack.\n\
            • <code>.mtoi</code> | <code>.toimg</code> {reply} — Ubah stiker ke gambar.\n\
            • <code>.mmf</code> {atas;bawah} {reply} — Tambah teks meme ke stiker/foto.\n\
            • <code>.stt</code> {text} — Buat stiker dari teks.\n\
            • <code>.tiny</code> {reply} — Kecilkan ukuran stiker.\n\
            • <code>.packinfo</code> {reply} — Info lengkap sticker pack.",
    },
    HelpModule {
        slug: "sudo",
        title: "Sudo",
        body_html: "Document for <b>Sudo:</b>\n\n\
            <b>Sudo Users:</b>\n\
            <i>Memberikan akses kendali userbot kamu kepada orang lain yang dipercaya.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.addsudo</code> {reply/user_id} — Tambah user ke SUDO.\n\
            • <code>.delsudo</code> {reply/user_id} — Hapus user dari SUDO.\n\
            • <code>.listsudo</code> — Lihat daftar SUDO.",
    },
    HelpModule {
        slug: "tools",
        title: "Tools",
        body_html: "Document for <b>Tools:</b>\n\n\
            <b>Copy Media:</b>\n\
            <i>Mengambil media atau konten dari chat public maupun restricted.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.copy</code> {link} — Salin media/pesan ke chat ini (reply foto = custom thumb).\n\
            • <code>.copyme</code> {link} — Salin ke Saved Messages.\n\
            • <code>.mcopy</code> {link} (pro) — Salin Media Group / album.\n\
            • <code>.scopy</code> {story_link} (pro) — Salin Telegram Story.\n\
            • <code>.send</code> / <code>.sendme</code> {reply} — Salin media reply / timer.\n\
            • <code>.cancelcopy</code> {task_id} — Batalkan transfer aktif.\n\
            • <code>.tgm</code> {reply media/teks} — Upload foto/media jadi direct link (atau teks ke halaman publik).\n\
            • <code>.tolink</code> {reply media} — Upload foto/video/file jadi direct link.",
    },
    HelpModule {
        slug: "translator",
        title: "Translator",
        body_html: "Document for <b>Translator:</b>\n\n\
            <b>Translate:</b>\n\
            <i>Menerjemahkan teks secara cepat ke berbagai bahasa.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.tr</code> | <code>.translate</code> {lang_code} {text/reply}\n\
            • Contoh: <code>.tr id hello world</code>",
    },
    HelpModule {
        slug: "vctools",
        title: "Vctools",
        body_html: "Document for <b>VcTools:</b>\n\n\
            <b>VoiceChat Tools:</b>\n\
            <i>Mengontrol Obrolan Suara (OS) grup dan melakukan Fake OS menggunakan hybrid ntgcalls sidecar.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.joinvc</code> | <code>.naik</code> [@grup] — Masuk ke obrolan suara.\n\
            • <code>.gbut</code> / <code>.runyek</code> — Masuk OS dengan audio preset.\n\
            • <code>.leavevc</code> | <code>.turun</code> | <code>.end</code> — Keluar dari obrolan suara.\n\
            • <code>.startvc</code> [judul] — Mulai obrolan suara.\n\
            • <code>.stopvc</code> — Hentikan obrolan suara.\n\
            • <code>.vctitle</code> | <code>.judulos</code> {judul} — Ubah judul OS.",
    },
    HelpModule {
        slug: "write",
        title: "Write",
        body_html: "Document for <b>Write:</b>\n\n\
            <b>Writing in Book:</b>\n\
            <i>Merubah teks menjadi gambar kertas buku bertuliskan tangan.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.write</code> | <code>.nulis</code> {text/reply}",
    },
    HelpModule {
        slug: "youtube",
        title: "YouTube",
        body_html: "Document for <b>YouTube:</b>\n\n\
            <b>YouTube Downloader:</b>\n\
            <i>Mendownload video maupun lagu MP3 langsung dari YouTube.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.vid</code> | <code>.video</code> {judul/link}\n\
            • <code>.song</code> | <code>.lagu</code> {judul/link}",
    },
    HelpModule {
        slug: "zombies",
        title: "Zombies",
        body_html: "Document for <b>Zombies:</b>\n\n\
            <b>Cleaning Deleted Account:</b>\n\
            <i>Membersihkan semua akun terhapus (Deleted Accounts) di dalam grup.</i>\n\n\
            <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
            • <code>.zombies</code> — Keluarkan semua akun terhapus di grup.",
    },
];

/// Exact Ria `.menu`/`.help` header text: `<b>Help Modules</b>\n    <b>Prefixes:</b> <code>! . - ^</code>`.
pub fn build_help_top_text(prefixes: &[String]) -> String {
    let joined = if prefixes.is_empty() {
        "! . - ^".to_string()
    } else {
        cilik_plugins::command::format_prefixes_display(prefixes)
    };
    let escaped = cilik_plugins::plugins::escape_html(&joined);
    format!("<b>Help Modules</b>\n    <b>Prefixes:</b> <code>{escaped}</code>")
}

/// Exact v1 `paginate_modules` layout:
/// - 2 columns × 4 rows (8 modules per page)
/// - Colored nav row: `[« (primary), "1/5" (danger), » (primary)]`
/// - Bottom row: `[Close]`
pub fn build_v1_help_page(
    page_n: usize,
    prefixes: &[String],
    close_cb: &str,
) -> (String, Value) {
    let pairs: Vec<&[HelpModule]> = HELP_MODULES.chunks(2).collect();
    let max_pages = (pairs.len() + 3) / 4; // ceil(pairs / 4)
    let page = page_n % max_pages;
    let start = page * 4;
    let end = (start + 4).min(pairs.len());

    let mut rows: Vec<Value> = Vec::with_capacity(6);
    for pair in &pairs[start..end] {
        let row: Vec<Value> = pair
            .iter()
            .map(|m| {
                json!({
                    "text": m.title,
                    "callback_data": format!("help_module({},{page})", m.slug)
                })
            })
            .collect();
        rows.push(Value::Array(row));
    }

    if pairs.len() > 4 {
        rows.push(json!([
            {
                "text": "«",
                "callback_data": format!("help_prev({page})"),
                "style": "primary"
            },
            {
                "text": format!("{}/{max_pages}", page + 1),
                "callback_data": "ignore",
                "style": "danger"
            },
            {
                "text": "»",
                "callback_data": format!("help_next({page})"),
                "style": "primary"
            }
        ]));
    }

    rows.push(json!([
        {
            "text": "Close",
            "callback_data": close_cb
        }
    ]));

    (
        build_help_top_text(prefixes),
        json!({ "inline_keyboard": rows }),
    )
}

/// Resolve the single prefix token shown in `.help` command examples:
/// - `none` / `""` → `""` (empty, e.g. `ping`)
/// - custom symbol (e.g. `!`) → HTML-escaped symbol (e.g. `!ping`)
/// - empty list → default `"."`
pub fn resolve_display_prefix(prefixes: &[String]) -> String {
    let Some(first) = prefixes.first() else {
        return ".".to_string();
    };
    if first.is_empty() || first.eq_ignore_ascii_case("none") {
        String::new()
    } else {
        cilik_plugins::plugins::escape_html(first)
    }
}

/// Replace canonical `<code>.<cmd>` markers in module help HTML with the user's active prefix.
pub fn apply_user_prefix_to_help_html(html: &str, prefixes: &[String]) -> String {
    let pfx = resolve_display_prefix(prefixes);
    html.replace("<code>.", &format!("<code>{pfx}"))
}

/// Exact v1 module detail view with module-specific sub-buttons + `[« Back (primary) | Close]`.
pub fn build_v1_module_detail(
    slug: &str,
    page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let clean = slug.to_ascii_lowercase();
    let module = HELP_MODULES
        .iter()
        .find(|m| m.slug == clean)
        .unwrap_or(&HELP_MODULES[0]);

    let back_close_row = json!([
        {
            "text": "« Back",
            "callback_data": format!("help_back({page})"),
            "style": "primary"
        },
        {
            "text": "Close",
            "callback_data": format!("close {owner_uid}")
        }
    ]);

    let rows = match module.slug {
        "translator" => vec![
            json!([{"text": "Lang - Code", "callback_data": format!("trans_code lang_code {page}")}]),
            back_close_row,
        ],
        "fun" => vec![
            json!([
                {"text": "Kata Toxic", "callback_data": format!("fun_code toxic_code {page}")},
                {"text": "Kata Random", "callback_data": format!("fun_code random_code {page}")}
            ]),
            back_close_row,
        ],
        "admin" => vec![
            json!([
                {"text": "User", "callback_data": format!("admin admin_user {page}")},
                {"text": "Group", "callback_data": format!("admin admin_group {page}")}
            ]),
            back_close_row,
        ],
        "animation" => vec![
            json!([{"text": "Custom Animasi", "callback_data": format!("custom_anim 1 {page}")}]),
            json!([
                {"text": "«", "callback_data": format!("prev_anim 1 {page}")},
                {"text": "»", "callback_data": format!("next_anim 1 {page}")}
            ]),
            back_close_row,
        ],
        "game" => vec![
            json!([
                {"text": "Uno 🃏", "callback_data": format!("game_help uno {page}")},
                {"text": "Suit 🗿📄✂️", "callback_data": format!("game_help suit {page}")}
            ]),
            back_close_row,
        ],
        _ => vec![back_close_row],
    };

    (
        apply_user_prefix_to_help_html(module.body_html, prefixes),
        json!({ "inline_keyboard": rows }),
    )
}

/// Exact v1 sub-menu builders (`admin`, `game_help`, `trans_code`, `fun_code`, `custom_anim`).
pub fn build_v1_admin_submenu(
    action: &str,
    back_page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let close_btn = json!({"text": "Close", "callback_data": format!("close {owner_uid}")});
    match action {
        "admin_group" => (
            apply_user_prefix_to_help_html(
                "Document for <b>admins (groups):</b>\n\n\
                 <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
                 • <code>.pin</code> {reply} — Menyematkan pesan dalam grup.\n\
                 • <code>.unpin</code> {reply} — Melepaskan pin pesan dalam grup.\n\
                 • <code>.lock</code> / <code>.unlock</code> / <code>.locks</code> — Atur izin grup.\n\
                 • <code>.staff</code> — Daftar owner &amp; admin grup.",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("admin admin_back {back_page}"), "style": "primary"}, close_btn]]}),
        ),
        "admin_user" => (
            apply_user_prefix_to_help_html(
                "Document for <b>admins (users):</b>\n\n\
                 <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
                 • <code>.kick</code> {id/username/reply} — Keluarkan pengguna dari grup.\n\
                 • <code>.ban</code> {id/username/reply} — Blokir/ban pengguna dari grup.\n\
                 • <code>.unban</code> {id/username/reply} — Buka blokiran pengguna.\n\
                 • <code>.mute</code> {id/username/reply} — Bisukan pengguna di grup.\n\
                 • <code>.unmute</code> {id/username/reply} — Buka bisu pengguna.",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("admin admin_back {back_page}"), "style": "primary"}, close_btn]]}),
        ),
        _ => build_v1_module_detail("admin", back_page, owner_uid, prefixes),
    }
}

pub fn build_v1_game_submenu(
    action: &str,
    back_page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let close_btn = json!({"text": "Close", "callback_data": format!("close {owner_uid}")});
    match action {
        "uno" => (
            apply_user_prefix_to_help_html(
                "Document for <b>Uno Game 🃏:</b>\n\n\
                 <b>Cara Bermain:</b>\n\
                 1. Ketik <code>.uno</code> di grup chat untuk membuat lobby.\n\
                 2. Pemain lain dapat menekan tombol <b>➕ Gabung UNO</b>.\n\
                 3. Setelah minimal 2 pemain bergabung, tekan <b>▶️ Mulai Game</b>.\n\
                 4. Tekan <b>🃏 Tarik Kartu / Main</b> saat giliranmu!",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("game_help back {back_page}"), "style": "primary"}, close_btn]]}),
        ),
        "suit" => (
            apply_user_prefix_to_help_html(
                "Document for <b>Suit Game 🗿📄✂️:</b>\n\n\
                 <b>Cara Bermain:</b>\n\
                 1. Ketik <code>.suit @user</code> atau reply pesan lawan di grup.\n\
                 2. Kedua pemain memilih <b>✊ Batu</b>, <b>✌️ Gunting</b>, atau <b>✋ Kertas</b> lewat tombol inline.\n\
                 3. Setelah kedua pemain memilih, pemenang langsung diumumkan!",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("game_help back {back_page}"), "style": "primary"}, close_btn]]}),
        ),
        _ => build_v1_module_detail("game", back_page, owner_uid, prefixes),
    }
}

pub fn build_v1_trans_submenu(
    action: &str,
    back_page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let close_btn = json!({"text": "Close", "callback_data": format!("close {owner_uid}")});
    if action == "lang_code" {
        (
            apply_user_prefix_to_help_html(
                "<b>Lang Code</b>\n\n\
                 <code>af</code> : Afrikaans - <code>ar</code> : Arabic\n\
                 <code>cs</code> : Czech - <code>de</code> : German\n\
                 <code>el</code> : Greek - <code>en</code> : English\n\
                 <code>es</code> : Spanish - <code>fr</code> : French\n\
                 <code>hi</code> : Hindi - <code>id</code> : Indonesian\n\
                 <code>is</code> : Icelandic - <code>it</code> : Italian\n\
                 <code>ja</code> : Japanese - <code>jw</code> : Javanese\n\
                 <code>ko</code> : Korean - <code>la</code> : Latin\n\
                 <code>my</code> : Myanmar - <code>ne</code> : Nepali\n\
                 <code>nl</code> : Dutch - <code>pt</code> : Portuguese\n\
                 <code>ru</code> : Russian - <code>su</code> : Sundanese\n\
                 <code>sv</code> : Swedish - <code>th</code> : Thai\n\
                 <code>tl</code> : Filipino - <code>tr</code> : Turkish\n\
                 <code>vi</code> : Vietnamese - <code>zh</code> : Chinese\n\n\
                 <b>Example:</b> <code>.tr id hello world</code>",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("trans_code lang_back {back_page}"), "style": "primary"}, close_btn]]}),
        )
    } else {
        build_v1_module_detail("translator", back_page, owner_uid, prefixes)
    }
}

pub fn build_v1_fun_submenu(
    action: &str,
    back_page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let close_btn = json!({"text": "Close", "callback_data": format!("close {owner_uid}")});
    match action {
        "toxic_code" => (
            apply_user_prefix_to_help_html(
                "<b>Kata kata Toxic / Animasi</b>\n\n\
                 <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
                 • <code>.santet</code> — Animasi santet online\n\
                 • <code>.babi</code> — Animasi babi\n\
                 • <code>.dino</code> — Animasi dinosaurus",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("fun_code un_fun_back {back_page}"), "style": "primary"}, close_btn]]}),
        ),
        "random_code" => (
            apply_user_prefix_to_help_html(
                "<b>Kata kata Random</b>\n\n\
                 <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
                 • <code>.hay</code> / <code>.hai</code> — kata hai\n\
                 • <code>.lipkol</code> — kata lipkol\n\
                 • <code>.p</code> / <code>.l</code> — salam cepat",
                prefixes,
            ),
            json!({"inline_keyboard": [[{"text": "« Back", "callback_data": format!("fun_code un_fun_back {back_page}"), "style": "primary"}, close_btn]]}),
        ),
        _ => build_v1_module_detail("fun", back_page, owner_uid, prefixes),
    }
}

pub fn build_v1_anim_page(
    range: usize,
    back_page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let text = match range {
        2 => "Document for <b>Animation (2/3):</b>\n\n\
              <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
              • <code>.love</code> | <code>.lope</code> — Animasi hati pelangi\n\
              • <code>.sayang</code> — Animasi sayang\n\
              • <code>.cinta</code> — Loading kirim cinta\n\
              • <code>.dino</code> — Dinosaurus kejar-kejaran",
        3 => "Document for <b>Animation (3/3):</b>\n\n\
              <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
              • <code>.heli</code> — ASCII Helikopter\n\
              • <code>.babi</code> — Animasi babi\n\
              • <code>.santet</code> — Animasi santet online",
        _ => HELP_MODULES
            .iter()
            .find(|m| m.slug == "animation")
            .map(|m| m.body_html)
            .unwrap_or(""),
    };
    let markup = json!({
        "inline_keyboard": [
            [{"text": "Custom Animasi", "callback_data": format!("custom_anim {range} {back_page}")}],
            [
                {"text": "«", "callback_data": format!("prev_anim {range} {back_page}")},
                {"text": "»", "callback_data": format!("next_anim {range} {back_page}")}
            ],
            [
                {"text": "« Back", "callback_data": format!("help_back({back_page})"), "style": "primary"},
                {"text": "Close", "callback_data": format!("close {owner_uid}")}
            ]
        ]
    });
    (apply_user_prefix_to_help_html(text, prefixes), markup)
}

pub fn build_v1_custom_anim_help(
    range: usize,
    back_page: usize,
    owner_uid: i64,
    prefixes: &[String],
) -> (String, Value) {
    let text = "<b>Custom Animation</b>\n\
        <i>Dengan fitur ini kamu bisa membuat Custom Animasi sesuka hatimu!</i>\n\n\
        <b>ᴄᴏᴍᴍᴀɴᴅ:</b>\n\
        • <code>.addanim {nama}</code> (balas ke pesan berisi baris animasi)\n\
        • <code>.delanim {nama}</code> — Hapus animasi\n\
        • <code>.listanim</code> — Lihat daftar animasi\n\n\
        <b>Contoh Teks Animasi:</b>\n\
        <code>Halo semua\nsleep(2)\nAku pakai Riaa Userbot\nsleep(2)\n🗿🗿🗿</code>\n\n\
        Gunakan <code>*{nama}</code> untuk menjalankan animasi 🔥";
    let markup = json!({
        "inline_keyboard": [
            [{"text": "Kembali ke Animation", "callback_data": format!("anim_menu {range} {back_page}"), "style": "primary"}],
            [{"text": "Close", "callback_data": format!("close {owner_uid}")}]
        ]
    });
    (apply_user_prefix_to_help_html(text, prefixes), markup)
}

/// Format uptime duration identically to v1 `_human_time_duration` (e.g. `2d:5h:14m:32s`).
pub fn format_human_uptime(mut seconds: u64) -> String {
    if seconds == 0 {
        return "0s".to_string();
    }
    const UNITS: &[(&str, u64)] = &[
        ("w", 60 * 60 * 24 * 7),
        ("d", 60 * 60 * 24),
        ("h", 60 * 60),
        ("m", 60),
        ("s", 1),
    ];
    let mut parts = Vec::new();
    for (unit, div) in UNITS {
        let amt = seconds / div;
        seconds %= div;
        if amt > 0 {
            parts.push(format!("{amt}{unit}"));
        }
    }
    parts.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_help_pagination_matches_2x4_grid_and_styles() {
        let prefs = vec![".".into(), "!".into(), "-".into(), "^".into()];
        let (html, markup) = build_v1_help_page(0, &prefs, "close 12345");
        assert!(html.contains("<b>Help Modules</b>"));
        assert!(html.contains("<code>. ! - ^</code>"));

        let rows = markup["inline_keyboard"].as_array().unwrap();
        // 4 module rows + 1 nav row + 1 Close row = 6 rows!
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].as_array().unwrap().len(), 2);
        assert_eq!(rows[0][0]["text"], "Admin");
        assert_eq!(rows[0][0]["callback_data"], "help_module(admin,0)");

        // Nav row: « (primary) | 1/5 (danger) | » (primary)
        let nav = rows[4].as_array().unwrap();
        assert_eq!(nav.len(), 3);
        assert_eq!(nav[0]["text"], "«");
        assert_eq!(nav[0]["style"], "primary");
        assert_eq!(nav[1]["text"], "1/5");
        assert_eq!(nav[1]["style"], "danger");
        assert_eq!(nav[2]["text"], "»");
        assert_eq!(nav[2]["style"], "primary");

        // Close row
        assert_eq!(rows[5][0]["text"], "Close");
        assert_eq!(rows[5][0]["callback_data"], "close 12345");
    }

    #[test]
    fn v1_module_detail_has_custom_subbuttons_and_back_close() {
        let prefs = vec![".".into()];
        let (_, game_kb) = build_v1_module_detail("game", 1, 777, &prefs);
        let rows = game_kb["inline_keyboard"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0]["text"], "Uno 🃏");
        assert_eq!(rows[0][1]["text"], "Suit 🗿📄✂️");
        assert_eq!(rows[1][0]["text"], "« Back");
        assert_eq!(rows[1][0]["style"], "primary");
        assert_eq!(rows[1][1]["text"], "Close");
    }

    #[test]
    fn v1_module_detail_adapts_commands_to_user_prefix_and_none_mode() {
        let none_prefs = vec!["".to_string()];
        let (conv_none, _) = build_v1_module_detail("converter", 0, 1, &none_prefs);
        assert!(conv_none.contains("<code>toaudio</code>"));
        assert!(!conv_none.contains("<code>.toaudio</code>"));
        assert!(conv_none.contains("(.mp3)"));

        let bang_prefs = vec!["!".to_string(), ".".to_string()];
        let (pm_bang, _) = build_v1_module_detail("pmpermit", 0, 1, &bang_prefs);
        assert!(pm_bang.contains("<code>!pmpermit</code>"));
        assert!(pm_bang.contains("<code>!ok</code>"));

        let (admin_none, _) = build_v1_admin_submenu("admin_user", 0, 1, &none_prefs);
        assert!(admin_none.contains("<code>kick</code>"));
        assert!(!admin_none.contains("<code>.kick</code>"));
    }

    #[test]
    fn formats_v1_human_uptime_duration() {
        assert_eq!(format_human_uptime(0), "0s");
        assert_eq!(format_human_uptime(3665), "1h:1m:5s");
        assert_eq!(format_human_uptime(90061), "1d:1h:1m:1s");
    }
}
