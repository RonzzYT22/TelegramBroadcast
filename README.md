<div align="center">

<img src="assets/logo.png" alt="Logo Ronzz YT" width="110" />

[![Telegram](https://img.shields.io/badge/Telegram-@ronzzyt-26A5E4?style=for-the-badge&logo=telegram&logoColor=white)](https://t.me/ronzzyt)
[![YouTube](https://img.shields.io/badge/YouTube-Ronzz%20YT-FF0000?style=for-the-badge&logo=youtube&logoColor=white)](https://youtube.com/c/RonzzYT)

# Telegram Broadcast

Userbot broadcast Telegram berbasis Rust untuk mengirim pesan promosi ke banyak grup dari akun sendiri.

![Rust](https://img.shields.io/badge/Rust-2021-orange)
![grammers](https://img.shields.io/badge/grammers-0.12.0-blue)

</div>

## Daftar Isi

- [Fitur Utama](#fitur-utama)
- [Peringatan Penting](#peringatan-penting)
- [Mulai Cepat](#mulai-cepat)
- [Konfigurasi](#konfigurasi)
- [Daftar Command](#daftar-command)
- [Cara Kerja Singkat](#cara-kerja-singkat)
- [Deployment](#deployment)
- [Struktur Proyek](#struktur-proyek)
- [Pemecahan Masalah](#pemecahan-masalah)
- [Batasan yang Diketahui](#batasan-yang-diketahui)

## Fitur Utama

- Multi-akun dalam satu proses dengan worker dan penyimpanan terpisah per akun.
- Kontrol penuh dari Saved Messages maupun langsung dari dalam grup milik sendiri.
- Broadcast teks, media caption, reply lintas chat, dan album dalam mode `copy` atau `forward`.
- Penjadwalan interval otomatis dengan pencegahan tumpang tindih dan recovery saat restart.
- Blacklist manual dan otomatis saat grup bermasalah (banned, slowmode tinggi, hak kirim dicabut).
- Login QR langsung di terminal/console (dengan opsi ke-2 nomor telepon + OTP + 2FA).
- Penyimpanan state JSON atomik dan session SQLite yang tahan terhadap shutdown paksa (`SIGKILL`).

## Peringatan Penting

> [!WARNING]
> Penggunaan userbot untuk broadcast memiliki risiko pembatasan (`FLOOD_WAIT` atau `PEER_FLOOD`) hingga ban akun oleh Telegram. Kirim pesan hanya ke grup yang memang mengizinkan promosi dengan jeda yang wajar, dan jangan pernah membagikan file `.env` atau folder `data/` karena berisi kredensial API serta session login akun Anda.

## Mulai Cepat

Pastikan `TG_API_ID` dan `TG_API_HASH` sudah didapat dari [my.telegram.org](https://my.telegram.org), serta `.env` dan `data/` tidak pernah di-commit ke Git.

1. Salin file contoh environment lalu isi kredensial Telegram Anda:

   ```bash
   cp .env.example .env
   ```

2. Pastikan akun target aktif di `config.toml` (`enabled = true`):

   ```bash
   cat config.toml
   ```

3. Login akun pertama lewat QR code (atau tambah `--otp` untuk nomor + OTP):

   ```bash
   cargo run -- login akun1
   ```

4. Jalankan userbot dalam mode release (tanpa argumen otomatis masuk mode `run`):

   ```bash
   cargo run --release
   ```

5. Buka **Saved Messages** di akun tersebut lalu kirim `/help` untuk memastikan bot membalas.

## Konfigurasi

| File / Variabel | Fungsi | Contoh | Wajib |
|---|---|---|---|
| `.env` (`TG_API_ID`) | ID aplikasi Telegram MTProto | `123456` | Ya |
| `.env` (`TG_API_HASH`) | Hash aplikasi Telegram MTProto | `abcdef012345...` | Ya |
| `.env` (`DATA_DIR`) | Lokasi penyimpanan session dan JSON | `./data` | Tidak |
| `.env` (`RUST_LOG`) | Level log console | `tg_broadcast=info,warn` | Tidak |
| `config.toml` (`name`) | Nama folder dan label akun | `"akun1"` | Ya |
| `config.toml` (`enabled`) | Aktifkan atau nonaktifkan worker akun | `true` | Ya |
| `config.toml` (`api_id`, `api_hash`) | Override kredensial per akun | `123456` | Tidak |
| `settings.json` (`delay_min_secs`, `delay_max_secs`) | Rentang jeda acak antar grup (detik) | `3` dan `7` | Otomatis |
| `settings.json` (`default_mode`) | Mode kirim bawaan (ubah via `/set mode`) | `"copy"` | Otomatis |
| `settings.json` (`daily_send_limit`) | Batas kirim harian per akun | `1000` | Otomatis |
| `settings.json` (`max_flood_wait_secs`) | Batas tunggu `FLOOD_WAIT` (detik) | `600` | Otomatis |
| `settings.json` (`max_slowmode_wait_secs`) | Batas tunggu slowmode (detik) | `30` | Otomatis |
| `settings.json` (`progress_every_n`) | Interval update pesan progress (grup) | `20` | Otomatis |
| `settings.json` (`ui_style`) | Gaya pesan (`rich` HTML / `plain`) | `"rich"` | Otomatis |

File `settings.json` dibuat otomatis di `data/<akun>/settings.json` pada saat akun pertama kali berjalan.

## Daftar Command

Semua command dapat dikirim di **Saved Messages**, atau langsung di dalam grup/channel dari akun Anda sendiri (pesan command di grup otomatis dihapus dan balasan dikirim ke Saved Messages).

### Broadcast

| Command | Fungsi | Contoh |
|---|---|---|
| `/broadcast <teks>` | Kirim teks ke grup aktif non-blacklist | `/broadcast Promo hari ini` |
| `/broadcast` | Kirim media caption atau reply pesan/album | `/broadcast` (reply pesan) |
| `/broadcast forward` | Forward reply dengan label channel/user sumber | `/broadcast forward` (reply pesan) |
| `/broadcast dry [teks]` | Simulasi kirim tanpa mengirim ke grup | `/broadcast dry Promo` |
| `/schedule <durasi>` | Jadwalkan broadcast (`[forward]` untuk label asal) | `/schedule 2h forward` (reply pesan) |
| `/jobs` | Lihat daftar jadwal aktif | `/jobs` |
| `/deljob <id>` | Hapus jadwal berdasarkan ID | `/deljob 1` |

### Kontrol

| Command | Fungsi | Contoh |
|---|---|---|
| `/pause` | Jeda broadcast aktif dan scheduler | `/pause` |
| `/resume` | Lanjutkan broadcast dan scheduler | `/resume` |
| `/cancel` | Batalkan run aktif (jadwal tetap ada) | `/cancel` |
| `/cancel all` | Batalkan run aktif dan hapus semua jadwal | `/cancel all` |
| `/status` | Cek status worker, progress, dan kuota | `/status` |

### Blacklist

| Command | Fungsi | Contoh |
|---|---|---|
| `/bl [target] [alasan]` | Blacklist grup (tanpa target jika di grup) | `/bl @grup_a spam` |
| `/unbl [target]` | Hapus blacklist (tanpa target jika di grup) | `/unbl` |
| `/listbl [hal]` | Tampilkan daftar blacklist | `/listbl 1` |
| `/blreason [id] <alasan>` | Ubah alasan blacklist grup | `/blreason -100123 penuh` |
| `/clearbl auto` | Hapus semua blacklist otomatis | `/clearbl auto` |

### Grup

| Command | Fungsi | Contoh |
|---|---|---|
| `/sync` | Sinkron ulang daftar grup dari Telegram | `/sync` |
| `/groups [hal]` | Tampilkan daftar grup terpaginasi | `/groups 1` |

### Lainnya

| Command | Fungsi | Contoh |
|---|---|---|
| `/history [n]` | Lihat ringkasan `n` broadcast terakhir | `/history 5` |
| `/set delay <min> <max>` | Ubah jeda acak antar grup (detik) | `/set delay 5 12` |
| `/set mode <copy\|forward>` | Ubah mode bawaan (`copy` tanpa label, `forward` bawa label) | `/set mode forward` |
| `/set style <rich\|plain>` | Ubah format balasan bot | `/set style plain` |
| `/help` | Tampilkan panduan ringkas | `/help` |

## Cara Kerja Singkat

```mermaid
flowchart LR
    A[Target Grup Aktif] --> B[Kirim / Copy / Forward]
    B --> C{Sukses?}
    C -- Ya --> D[Jeda Acak Min-Max]
    C -- Error --> E[FloodWait / Retry / Auto-BL]
    D --> F[Update Progress & Laporan]
    E --> F
```

Setiap run mengambil daftar grup aktif dari `groups.json` yang tidak ada di `blacklist.json` dan belum melewati batas harian. Setelah setiap pengiriman, worker menunggu jeda acak, menangani error Telegram secara terklasifikasi, lalu memperbarui satu pesan progress hingga selesai menjadi ringkasan akhir.

## Deployment

> [!TIP]
> Butuh server Pterodactyl siap pakai? Tersedia panel/server Pterodactyl mulai dari **Rp5.000/bulan** di [@RzPteroBot](https://t.me/RzPteroBot).
> Alur beli otomatis via Private Chat: kirim `/start` -> pilih `/plan` -> isi username akun panel -> pilih egg **Rust Generic** -> bayar via **QRIS** instan atau **Saldo** (`/topup`), lalu detail login panel langsung dikirim otomatis.

<details open>
<summary>Pterodactyl (egg Rust Generic tanpa modifikasi, Utama)</summary>

Panduan ini kompatibel dengan egg bawaan **Rust Generic** (`ghcr.io/pelican-eggs/yolks:rust_latest`) tanpa mengubah startup command, variabel, maupun penanda siap.

1. Push repo ke Git (privat disarankan). Pastikan `.gitignore` mengecualikan `data/`, `.env`, `target/`, `*.session`, `*.sqlite3`, `*-wal`, `*-shm`, serta `Cargo.lock` dan `.cargo/config.toml` ikut di-commit.
2. Isi variabel egg: `GIT_ADDRESS`, `BRANCH`, `USERNAME`, `ACCESS_TOKEN`, dan `AUTO_UPDATE` (`0` disarankan).
3. Pilih image `Rust latest`, klik Install hingga selesai, lalu upload `.env` ke `/home/container/.env` lewat File Manager.
4. Start server. Egg menjalankan `cargo run --release` tanpa argumen.
5. Jika belum ada akun yang terhubung, console otomatis menampilkan QR code untuk `akun1` dan mencetak baris penanda `change this part` agar status panel berubah ke **Running**. Ketik `otp` bila ingin memakai nomor telepon + OTP.
6. Saat akun sudah berjalan, tambah akun baru langsung dari console dengan mengetik `login namaakunbaru` (QR) atau `login otp namaakunbaru` (OTP).

Estimasi resource server: RAM build pertama sekitar 1.5–2 GB (`jobs = 2` di `.cargo/config.toml`), RAM berjalan 50–150 MB, disk 1.5–2.5 GB. Jika terkena `SIGKILL` saat Stop, penulisan JSON atomik menjaga file tetap utuh dan run yang terputus otomatis ditandai `aborted` saat start ulang.

</details>

<details>
<summary>Docker / VPS</summary>

1. Siapkan `.env` dan `config.toml` di root proyek, lalu login akun pertama kali:

   ```bash
   docker compose run --rm \
     tg-broadcast tg-broadcast login akun1
   ```

2. Jalankan layanan di background:

   ```bash
   docker compose up -d --build
   ```

Catatan: `docker-compose.yml` me-mount `config.toml` secara `:ro` (read-only), sehingga penambahan akun baru di console memerlukan edit `config.toml` manual atau menghapus `:ro`.

</details>

<details>
<summary>Menjalankan secara Lokal (Windows / Linux / macOS)</summary>

1. Pastikan Rust toolchain (`rustc` + `cargo`) dan compiler C (`gcc`/`clang` untuk SQLite bundled `libsql-ffi`) sudah terpasang.
2. Siapkan `.env` dan `config.toml`, lalu login dan jalankan:

   ```bash
   cargo run -- login akun1
   cargo run --release
   ```

3. Tekan `Ctrl+C` untuk berhenti dengan bersih (menutup session SQLite dan menyimpan state).

</details>

## Struktur Proyek

<details>
<summary>Lihat susunan folder proyek</summary>

```text
.
├── .cargo/          # Konfigurasi jumlah job build Cargo (RAM hemat)
├── assets/          # Aset gambar untuk dokumentasi
├── data/            # Session SQLite dan JSON per akun (tidak di-commit)
└── src/
    ├── account/     # Koneksi MTProto, login QR/OTP, listener, supervisor
    ├── broadcast/   # Engine broadcast, kontrol pause/cancel, payload, laporan
    ├── commands/    # Parser dan handler command Telegram
    └── ui/          # Formatter HTML/plain dan template tampilan balasan
```

</details>

## Pemecahan Masalah

<details>
<summary>Tabel kendala umum dan solusinya</summary>

| Gejala | Penyebab | Solusi |
|---|---|---|
| `TG_API_ID tidak ditemukan` | File `.env` belum ada atau kosong | Upload/buat `.env` di direktori kerja |
| Error `FLOOD_WAIT` berulang | Jeda antar grup terlalu singkat | Perbesar lewat `/set delay 8 15` |
| Run berhenti dengan `PEER_FLOOD` | Akun terkena pembatasan spam Telegram | Hentikan broadcast 24 jam, cek `@SpamBot` |
| `database is locked` pada session | Dua proses membuka session yang sama | Pastikan hanya satu instance bot berjalan |
| Build di server terhenti (`Killed`) | RAM container kurang saat kompilasi | Ubah `jobs = 1` di `.cargo/config.toml` |
| Panel tertahan di `Starting` | Belum ada baris `change this part` | Cek error `.env` atau kompilasi di console |

</details>

## Batasan yang Diketahui

- **Rich table native (`InputRichMessage`)**: ditolak server Telegram untuk akun user (`RICH_MESSAGE_UNSUPPORTED`), sehingga tabel dirender memakai blok `<pre>` monospace selebar maksimal 34 karakter.
- **Link invite privat (`t.me/+...` / `t.me/joinchat/...`)**: tidak dapat di-resolve di `/bl` atau `/unbl`; gunakan ID grup, `@username`, atau ketik langsung di grup.
- **Media khusus** (game, invoice, story) yang tidak didukung `to_raw_input_media()`: otomatis jatuh ke mode `forward` dan dicatat sebagai `fallback_forward`.
- **Album media**: hanya didukung saat me-reply salah satu item album, dan otomatis fallback ke `forward` bila ada item media yang tidak dapat disalin.
