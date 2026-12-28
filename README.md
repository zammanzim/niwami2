# Niwami2

Klien WhatsApp desktop untuk Windows yang ditulis ulang dari nol dengan **Rust + egui + whatsapp-rust**. Fase 1 berfokus pada inti aplikasi (MVP), lalu Fase 2 menambahkan dukungan media:

- Menautkan perangkat lewat kode QR (dan menautkan ulang bila sesi terputus).
- Daftar chat dengan pencarian lokal, pratinjau pesan terakhir, dan hitungan belum dibaca.
- Tampilan percakapan dengan gelembung pesan, pemisah hari, dan status pengiriman.
- Mengirim, menerima, dan mengirim ulang pesan teks (termasuk sinkronisasi riwayat).
- Menerima dan mengunduh media: foto, video, audio/pesan suara, dokumen, dan stiker. Pratinjau kecil (thumbnail) disimpan saat pesan masuk sehingga tetap tampil offline; berkas lengkap diunduh saat diminta lalu dibuka dengan aplikasi bawaan Windows.
- Mengirim foto (JPG/PNG/WebP) atau dokumen apa pun hingga 64 MB lewat tombol **Lampirkan**; teks yang sedang diketik di kotak pesan dipakai sebagai keterangan.
- Arsip chat lokal yang dienkripsi SQLCipher; kuncinya disimpan di Windows Credential Manager.
- Keluar / mengeluarkan perangkat beserta penghapusan sesi, arsip, dan cache media lokal.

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
- `account/archive.db` — arsip chat terenkripsi SQLCipher, termasuk metadata media (bukan berkasnya).
- `account/media/thumbs/` — pratinjau kecil media (JPEG/WebP/PNG) dari pesan masuk dan foto yang dikirim.
- `account/media/files/` — berkas media lengkap yang sudah diunduh atau dikirim dari komputer ini.

Nama berkas di `account/media/` memakai hash SHA-256 dari ID chat dan ID pesan, jadi tidak memuat nomor telepon atau nama kontak.

## Batasan Fase 2

- Media sekali lihat (view-once) hanya ditampilkan sebagai penanda teks dan tidak pernah diunduh atau dipratinjau.
- Yang bisa dikirim dari komputer ini baru foto dan dokumen; video, pesan suara, dan stiker belum bisa dibuat dari aplikasi.
- Batas ukuran unduh dan unggah adalah 64 MB per berkas. Pesan teks bisa dikirim ulang lewat tombol **Kirim ulang**; media yang gagal dikirim harus dilampirkan ulang.
- Cache media tidak dienkripsi (arsip chat tetap terenkripsi) dan ikut terhapus saat perangkat dikeluarkan.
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
- `src/model.rs` — tipe data `Action`, `Event`, `ChatSummary`, `MessageView`, `MediaView`, dan status koneksi.
- `src/backend.rs`, `src/backend/worker.rs` — thread worker dengan runtime Tokio sendiri; memegang klien WhatsApp dan arsip, mengunduh/mengunggah media di tugas terpisah, lalu memancarkan snapshot ke UI.
- `src/archive.rs`, `src/archive/encryption.rs` — arsip lokal (skema v2 dengan tabel `media`) dan pengelolaan kunci.
- `src/media.rs` — batas ukuran, deskriptor media, tata letak cache, dan pembuatan thumbnail foto.
- `src/ui/media.rs` — cache tekstur egui untuk pratinjau dan gambar penuh.
- `src/paths.rs`, `src/util.rs` — lokasi berkas dan pemformatan tampilan.

## Pengujian

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```
