# Keputusan Desain & Penyesuaian API `grammers 0.12.0`

## Penyesuaian terhadap `grammers-client 0.12.0`

Versi yang dipin di `Cargo.toml` dan `Cargo.lock` adalah `0.12.0` (`grammers-client`, `grammers-session`, `grammers-mtsender`, `grammers-tl-types`). Beberapa API berbeda dari kerangka di `PLANNING_TELEGRAM_BROADCAST_USERBOT.md`:

1. **Koneksi & session storage (`account/login.rs`)**
   - Kerangka planning memakai `Client::connect(Config { session: Session::load_file_or_create(...), ... })` dan `client.session().save_to_file(...)`.
   - Pada `0.12.0`, session persisten memakai `grammers_session::storages::SqliteSession::open(path).await`, dihubungkan melalui `grammers_mtsender::SenderPool::new(session, api_id)` dan `Client::new(pool.handle)`.
   - `pool.runner.run()` dijalankan di task tokio terpisah dan dihentikan lewat `client.disconnect()` diikuti `await` pada handle runner.
   - `SqliteSession` menyimpan auth key dan state langsung ke SQLite; tidak ada method `save_to_file`.
   - File `.gitignore` mengecualikan `*.session`, `*.session-wal`, dan `*.session-shm` karena SQLite membuat file pendamping WAL/SHM saat berjalan.

2. **Login OTP & 2FA (`account/login.rs`)**
   - `client.request_login_code(&phone, api_hash)` membutuhkan dua argumen (`phone` dan `api_hash`).
   - `client.check_password(pw_token, pw.as_bytes())` menerima `impl AsRef<[u8]>`.
   - Pembacaan stdin terminal dipindahkan ke `tokio::task::spawn_blocking` agar tidak memblokir thread async.

3. **Update stream, `PeerRef`, & filter Saved Messages (`account/listener.rs`)**
   - `client.next_update()` diganti dengan `client.stream_updates(updates, UpdatesConfiguration { catch_up: false }).await` lalu `stream.next().await`.
   - `PackedChat` di planning diganti dengan `PeerRef` (`PeerId` + `PeerAuth`) pada `grammers-session 0.12.0`. Untuk filter Saved Messages, `msg.chat().id()` diganti dengan `msg.peer_id()` (`PeerId`), dibandingkan langsung dengan `client.get_me().await?.id()`. Pada Fase 3/4, field `packed` di JSON akan menyimpan encoding hex dari `PeerRef` (`PeerId` + `PeerAuth`).
   - `Update::NewMessage(msg)` membungkus `grammers_client::message::Message` yang diekstrak dengan `msg.into_inner()` sebelum dikirim ke task handler.

4. **Pengiriman balasan command & copy media (`commands/handlers.rs`, `broadcast/payload.rs`)**
   - `InputMessage::text(...)` di planning merupakan constructor statis; pada `0.12.0`, API-nya berupa builder `InputMessage::new().text(...)`.
   - `InputMessage::copy_media` tidak ada di `0.12.0`. Copy media menggunakan `Media::to_raw_input_media()` yang menghasilkan `tl::enums::InputMedia` (seperti `InputMediaPhoto` dan `InputMediaDocument` beserta `file_reference`), lalu dipasang lewat `InputMessage::media(...)`. Untuk media `WebPage`, pesan dikirim sebagai teks dengan `link_preview(true)`. Untuk tipe media lain yang tidak didukung `to_raw_input_media()`, pengiriman fallback ke `forward_messages` dan dicatat `fallback_forward` di hasil run.
   - Reply lintas chat dari channel ("Reply in another chat") dibaca dari `MessageReplyHeader::Header { reply_to_peer_id, reply_to_msg_id }` dan diambil via `client.get_messages_by_id(...)`, karena `Message::get_reply()` di `0.12.0` hanya membaca peer chat saat ini.

## Keputusan Desain Fase 1-3

- **Atomic write di `JsonStore<T>`**: menulis ke `<nama>.json.tmp` lalu `tokio::fs::rename` di dalam `Mutex`. File korup saat `open` mengembalikan error tanpa menimpa file asli agar data dapat diperiksa manual.
- **Validasi nama akun**: `config::validate_account_name` menolak nama kosong atau mengandung `/`, `\`, `..` untuk mencegah path traversal pada folder `data/<akun>/`.
- **Parser command**: flag `dry`, `forward`, dan `copy` pada `/broadcast` serta `forward`/`copy` pada `/schedule` memeriksa batas kata (spasi) agar teks seperti `/broadcast dryrun` tidak salah dipotong. `parse_duration` menolak durasi `0m`/`0h`.
- **Credential per akun**: `config.toml` mendukung override opsional `api_id` dan `api_hash` per akun dengan fallback ke env `TG_API_ID` dan `TG_API_HASH`.
- **Encoding `packed` di `groups.rs`**: `PeerRef` di-encode sebagai 32 karakter hex little-endian (8 byte `bot_api_dialog_id` + 8 byte `PeerAuth::hash()`) tanpa dependensi crate `hex` tambahan.
- **Resolusi target `/bl` dan `/unbl`**: mencocokkan ID penuh (negatif), bare ID (positif), `@username`, link `t.me/<username>`, dan link `t.me/c/<id>/...` terhadap `groups.json`. Link invite privat (`t.me/+...` / `t.me/joinchat/...`) ditolak dengan pesan jelas karena tidak mengandung ID grup. Untuk `/unbl`, ID numerik tetap bisa dipakai meski grup sudah tidak ada di `groups.json`.
- **Filter Saved Messages (`account/listener.rs`)**: Telegram dapat mengirim `UpdateShortMessage` di Saved Messages dengan `outgoing=false` saat pesan dikirim dari perangkat lain milik akun yang sama. Filter cukup memeriksa `msg.peer_id() == my_id` karena hanya pemilik akun yang dapat mengirim pesan ke Saved Messages.
- **Pelacakan `daily_send_limit` lintas run (`models.rs`, `broadcast/engine.rs`)**: field opsional `daily_date` (`YYYY-MM-DD` UTC) dan `daily_sent` ditambahkan ke `history.json` dengan `#[serde(default)]` agar tetap kompatibel dengan file lama, bertahan saat restart, dan tetap akurat meski jumlah run dalam sehari melebihi 100.
- **Klasifikasi error `grammers 0.12.0` (`errors.rs`)**: `InvocationError::Rpc(rpc)` memisahkan angka dari `rpc.name` ke `rpc.value`, sehingga `FLOOD_WAIT` dan `SLOW_MODE_WAIT` langsung membaca durasi dari `rpc.value`. Error `Io`, `Transport`, `Dropped`, serta RPC 5xx diklasifikasikan sebagai `Transient` (retry maksimal 2x dengan backoff 3s dan 6s).
- **Jadwal stabil & recovery (`scheduler.rs`, `models.rs`)**: `next_run_at` dihitung dari waktu mulai run (`run_started_at + interval`), dan melompat ke slot masa depan jika run melebihi durasi interval. Saat restart, job `running` dikembalikan ke `scheduled` dan jadwal terlewat dijalankan sekali saja (`next_run_at = now`). Field opsional `caption_override` ditambahkan di `Content::ReplyRef` agar `/schedule` juga mendukung lampiran media langsung via caption.
- **Kontrol global (`broadcast/control.rs`)**: `/pause` menghentikan baik loop broadcast aktif maupun tick scheduler. `/resume` mengembalikan state ke `Running` jika ada run aktif atau `Idle` jika tidak ada. `/cancel all` membatalkan run aktif dan menghapus semua job interval terjadwal.
- **Supervisor multi-akun & graceful shutdown (`account/mod.rs`, `main.rs`)**: setiap akun `enabled` berjalan pada task terpisah (`run_supervised`) dengan backoff eksponensial 5s..120s (reset ke 5s setelah berjalan stabil >= 300s) khusus untuk crash/putus koneksi. Akun yang belum terotorisasi (`WorkerError::Unauthorized`) berhenti permanen untuk akun tersebut saja tanpa spam reconnect, sementara akun lain tetap berjalan; jika tidak ada satu pun akun yang bisa berjalan, proses keluar dengan kode non-zero. Saat `Ctrl+C` atau `SIGTERM`, `shutdown_tx` menghentikan listener (`stream.sync_update_state()`), membatalkan run aktif (`RunState::Cancelled`), menunggu scheduler & run selesai, melakukan `flush_all()`, menguras `notifier_handle`, lalu `client.disconnect()` dan menunggu `runner_handle` agar `SqliteSession` tertutup rapi.
- **Dukungan album / grouped media (`broadcast/payload.rs`)**: saat me-reply salah satu item album (`grouped_id().is_some()`), bot mengambil pesan di rentang `id - 9..=id + 9` pada peer sumber, menyaring yang memiliki `grouped_id` sama, lalu mengirim utuh via `Client::send_album` + `InputMedia::copy_media` (mode `copy`) atau `Client::forward_messages` dengan seluruh ID album (mode `forward` atau fallback jika ada item media yang tidak bisa disalin).
- **Kompatibilitas egg Pterodactyl "Rust Generic" tanpa modifikasi**:
  - **Penanda siap (`change this part`)**: egg Rust Generic menandai server sebagai Running hanya jika output log mengandung string literal `change this part`. Bot mencetak `Worker siap: <akun> (change this part)` tepat sekali per proses (dijaga `AtomicBool::compare_exchange`) setelah minimal satu worker terhubung dan terotorisasi.
  - **Profil release & `.cargo/config.toml`**: `lto = true` dan `codegen-units = 1` dilepas dari `[profile.release]` (`debug = false`, `strip = true`), dan `.cargo/config.toml` menetapkan `jobs = 2` agar build di container server hemat RAM.
  - **Ketahanan `SIGKILL`**: `Engine::run_acquired` mencatat run ke `history.json` sejak mulai (`status = "running"`) dan memperbaruinya berkala; saat startup, `recover_history_on_startup` menandai run `running` yang terputus menjadi `aborted`.
  - **Log non-TTY**: warna ANSI dinonaktifkan otomatis jika stdout bukan TTY atau `NO_COLOR` diset, agar log console Pterodactyl terbaca bersih.
  - **Dependency native**: hasil `cargo tree` tidak memuat `openssl-sys`; satu-satunya dependency C adalah `libsql-ffi` (SQLite bundled dari `grammers-session`).
- **Tampilan UI & hasil uji `InputRichMessage` (`ui/`)**:
  - `grammers-tl-types 0.12.0` menggunakan **LAYER 233** dan sudah menyediakan `InputRichMessage` (`inputRichMessage`, `inputRichMessageHTML`, `inputRichMessageMarkdown`) serta field `rich_message` pada `messages.sendMessage`.
  - Uji nyata mengirim `InputMessage::new().rich_message(InputRichMessage::html(...))` bertabel `<table>` di Saved Messages menggunakan akun user `akun1` ditolak server Telegram dengan error mentah: `request error: rpc error 400: RICH_MESSAGE_UNSUPPORTED caused by messages.sendMessage`.
  - Karena Telegram menolak `InputRichMessage` untuk akun user (khusus bot/fitur tertentu), semua tabel di `ui/views.rs` menggunakan blok `<pre>` monospace dengan lebar maksimum 34 karakter agar tidak terpotong di layar HP.
  - Parser HTML `grammers-client 0.12.0` (`features = ["html"]`) mendukung `<b>`/`<strong>`, `<i>`/`<em>`, `<s>`/`<del>`, `<u>`, `<blockquote>`, `<blockquote expandable>`, `<details>` (spoiler), `<code>`, `<pre>`, `<a href>`, dan `<time>`.
  - Untuk kolom tabel `<pre>`, `sanitize_table_text` menyaring karakter kontrol dan karakter di luar Latin umum/emoji agar lebar kolom monospace tetap sejajar, lalu memotong dengan `…`.
  - `ui/views.rs` memisahkan data netral (`StatusView`, `RunSummaryView`, dll.) dari rendering markup agar dukungan rich table dapat ditambahkan di masa depan tanpa mengubah handler.
- **Login QR langsung di konsol Pterodactyl & fallback OTP (Opsi ke-2)**:
  - Menggunakan raw TL `auth.exportLoginToken` + `auth.importLoginToken` (serta `account.getPassword` + `Client::check_password` jika akun memakai 2FA) di `src/account/login.rs`.
  - QR dirender memakai crate pure-Rust `qrcode` (`default-features = false`, nol dependensi tambahan) dengan mode `Dense1x2` terbalik untuk terminal berlatar gelap (Pterodactyl console), disertai tautan `tg://login?token=...`.
  - Saat `cargo run --release` berjalan dan **belum ada satu pun akun yang terhubung**, proses tidak langsung keluar melainkan mencetak penanda siap `(change this part)` dan otomatis menampilkan QR untuk akun pertama (default `akun1`).
  - Saat minimal satu akun sudah berjalan, pembaca `stdin` di OS thread terpisah (agar tidak memblokir shutdown Tokio) menerima perintah konsol:
    - `login <nama_akun>`: login akun baru lewat QR (default).
    - `login otp <nama_akun>`: login akun baru lewat nomor telepon + OTP (opsi ke-2).
    - `otp`: beralih ke mode nomor + OTP saat QR sedang menunggu scan.
    - `batal`: membatalkan proses login yang sedang berjalan.
  - Setelah login berhasil, `config::upsert_account` memperbarui `config.toml` secara atomik (`enabled = true`) dan langsung menjalankan worker akun baru tanpa perlu restart server.
