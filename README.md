# Niwami2

Klien WhatsApp desktop untuk Windows yang ditulis ulang dari nol dengan **Rust + egui + whatsapp-rust**. Fase 1 berfokus pada inti aplikasi (MVP):

- Menautkan perangkat lewat kode QR (dan menautkan ulang bila sesi terputus).
- Daftar chat dengan pencarian lokal, pratinjau pesan terakhir, dan hitungan belum dibaca.
- Tampilan percakapan dengan gelembung pesan, pemisah hari, dan status pengiriman.
- Mengirim, menerima, dan mengirim ulang pesan teks (termasuk sinkronisasi riwayat).
- Arsip chat lokal yang dienkripsi SQLCipher; kuncinya disimpan di Windows Credential Manager.
- Keluar / mengeluarkan perangkat beserta penghapusan sesi dan arsip lokal.

> Klien tidak resmi. Penggunaan dapat melanggar ketentuan layanan WhatsApp.

## Menjalankan

```powershell
cargo run --release
```

Opsi CLI:

- `--data-dir <DIR>` — memakai folder data lain (mengalahkan variabel lingkungan `NIWAMI2_DATA_DIR`).
- `-v`, `--verbose` — menaikkan level log.

Lokasi data bawaan mengikuti direktori roaming Windows untuk `app.niwami.niwami2`:

- `account/device.db` — penyimpanan sesi perangkat (whatsapp-rust).
- `account/archive.db` — arsip chat terenkripsi SQLCipher.

## Batasan Fase 1

- Media (foto, video, dokumen, stiker, pesan suara) hanya ditampilkan sebagai penanda teks; belum ada unduhan, unggahan, atau pratinjau.
- Panggilan, status, saluran, jajak pendapat, reaksi, balasan, sematan, dan pesan yang diedit belum ditampilkan sebagai fitur tersendiri.
- Hanya untuk Windows.
- Tanpa otomatisasi, bot, MCP, skrip, telemetri, atau backend pihak ketiga.

## Arsitektur

```
ui (egui) --Action--> app --Command--> backend/worker --> whatsapp-rust
   ^                                      |  |
   +----------Event (snapshot)------------+  +--> archive (SQLCipher SQLite)
```

- `src/ui/`, `src/app.rs` — antarmuka dan penerapan aksi; tidak pernah menyentuh jaringan atau database.
- `src/model.rs` — tipe data `Action`, `Event`, `ChatSummary`, `MessageView`, dan status koneksi.
- `src/backend.rs`, `src/backend/worker.rs` — thread worker dengan runtime Tokio sendiri; memegang klien WhatsApp dan arsip, lalu memancarkan snapshot ke UI.
- `src/archive.rs`, `src/archive/encryption.rs` — arsip lokal dan pengelolaan kunci.
- `src/paths.rs`, `src/util.rs` — lokasi berkas dan pemformatan tampilan.

## Pengujian

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```
