# Audit bug — 2 Desember 2026

Audit mencakup alur webhook → antrean → review/publikasi → worker → approval/merge,
penyimpanan kredensial, autentikasi/otorisasi dashboard, pembacaan diff GitHub,
transport LLM, serta kode pendukung proses, lock, dan upstream sync. Pemeriksaan
berupa pembacaan kode, tes reproduksi, suite regresi, typecheck, dan build lokal.
Ini bukan pengujian penetrasi atau pengujian layanan produksi.

## Temuan yang diperbaiki

| Temuan                                                           | Dampak sebelum perbaikan                                                                                       | Perilaku sekarang                                                                                            |
| ---------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| Identitas reviewer dicocokkan dengan substring                   | Akun biasa dengan nama mirip bot dapat menyuplai review atau verdict trivial yang dipercaya worker             | Hanya login App `mytheclipsebotreview[bot]` yang diterima; pencocokan tidak peka kapitalisasi                |
| Validasi webhook menerima secret kosong dan signature cacat      | Secret yang belum dikonfigurasi menjadi kunci HMAC publik; decoder hex mengabaikan suffix atau nibble tambahan | Secret harus tersedia dan header harus berbentuk `sha256=` dengan tepat 64 digit hex                         |
| JSON webhook hanya di-cast ke tipe TypeScript                    | Payload `null` melempar error; bentuk atau tipe field salah dapat lolos ke antrean                             | Schema Zod memvalidasi payload; bentuk salah menghasilkan HTTP 400                                           |
| Pemeriksaan terakhir sebelum approval hanya melihat mergeability | PR yang head-nya berubah, ditutup, atau dijadikan draft masih mendapat approval; merge tetap dicoba            | Baca ulang harus berhasil HTTP 200, PR terbuka, belum merged, bukan draft, dan SHA sama dengan yang diproses |
| Konten dasar rename dibaca memakai nama baru                     | Review kehilangan konten lama; fallback diff menampilkan rename sebagai penambahan seluruh file                | Konten merge-base memakai `previous_filename`, konten head memakai nama baru                                 |
| Salinan kredensial JSON memakai izin default                     | Private key dan webhook secret dapat tersimpan dengan mode 0644; mode saat create tidak memperbaiki file lama  | Kedua file dibatasi 0600 sebelum menulis isi, termasuk saat mengganti file lama                              |
| Error LLM non-JSON dibaca dua kali                               | HTTP 503 teks/HTML berubah menjadi `Body has already been read`, sehingga retry transient terlewat             | Body dibaca sekali; status dan pesan dipertahankan agar retry berjalan                                       |
| Pembatalan request LLM tidak lengkap                             | Signal yang sudah aborted diabaikan; listener tertinggal setelah request selesai                               | Signal awal dihormati, alasan abort diteruskan, listener dibersihkan                                         |

## Bukti regresi

Sebelum perubahan implementasi, tes reproduksi menghasilkan 12 kegagalan API,
7 kegagalan worker, dan 4 kegagalan transport LLM. Ini termasuk tes lama yang
sebelumnya justru mengharuskan penerimaan nama akun dengan substring bot;
kontrak tes tersebut diperbaiki karena memungkinkan impersonasi.

Sesudah perbaikan:

- API: **289 tes lolos** dalam 34 file.
- Worker: **861 tes lolos** dalam 35 file.
- Total: **1.150 tes lolos**, dibanding baseline 1.129.
- `pnpm typecheck`: API, worker, dan web lolos.
- `pnpm build`: API, worker, dan web lolos.
- `pnpm exec biome check apps/api apps/worker apps/web`: lolos; masih ada
  warning/informasi lama tentang `any`, template literal, dan versi schema Biome.
- `git diff --check`: lolos.

`pnpm check` di root berhenti pada pemeriksaan format berkas lokal tak terlacak
`graphify-out/`. Berkas itu sudah ada sebelum audit dan dibiarkan utuh. Pemeriksaan
lint aplikasi, typecheck, tes, dan build dijalankan secara terpisah.

## Batas verifikasi

Tidak ada panggilan mutasi GitHub, LLM produksi, deployment, atau perubahan
kredensial produksi. Perbaikan permission berlaku saat callback menulis file;
file lama pada deployment yang sudah berjalan belum diubah oleh audit ini.

Pemeriksaan ulang sebelum approval mempersempit race, tetapi PR masih bisa
berubah setelah pembacaan terakhir. Payload merge tetap menyertakan SHA sebagai
syarat agar GitHub menolak merge jika head berubah setelah diperiksa.

Temuan di atas adalah bug yang berhasil direproduksi dan diperbaiki, bukan
jaminan bahwa seluruh kemungkinan bug atau race di repositori telah habis.

## Audit lanjutan: keputusan auto-merge dan repair

Alur worker diperbaiki lagi berdasarkan tujuan auto-merge PR yang aman dan
memperbaiki PR yang rusak:

- Review yang memblokir keamanan kini bisa memicu repair walaupun CI hijau.
  Temuan review disertakan sebagai bukti dalam prompt; repair yang mendorong
  commit baru harus dinilai melalui review baru sebelum merge.
- Baris findings yang berisi masalah kini memblokir merge. Sebelumnya baris
  tersebut hanya mendapat penalti satu poin, sehingga review dengan temuan
  nyata masih bisa lulus pada skor 7/10.
- Marker no-code tidak lagi menonaktifkan agent ketika CI merah. Perbaikan
  lockfile deterministik tetap didahulukan; jika menghasilkan head baru,
  worker meminta review baru sebelum menggunakan penilaian lama.
- Catatan sudah-fixed tidak lagi menghentikan repair PR biasa ketika CI tetap
  merah. Tiga upaya pada head yang sama diikuti cooldown 30 menit, lalu worker
  dapat mencoba lagi. Head baru memulai hitungan baru; batas timeout agent yang
  sudah ada tetap berlaku secara terpisah.
- Prompt meminta perbaikan penyebab yang terbukti dan tes regresi, mengizinkan
  perubahan logika untuk memperbaiki bug, dan menghindari rewrite kosmetik.
- Jalur cepat Dependabot menghormati review bermasalah yang sudah ada pada head
  tersebut. Tanpa CI pengujian, worker meminta review lebih dulu. Commit yang
  didorong agent juga wajib mendapat review baru meskipun CI sudah hijau.
- Fixture state tes pipeline diklon agar perubahan satu kasus tidak bocor ke
  kasus berikutnya. Perubahan alur repair mengungkap ketergantungan antar-tes ini.

Verifikasi akhir audit lanjutan: `pnpm check` **lolos** (lint, typecheck,
289 tes API + 868 tes worker = **1.157 tes**), dan `pnpm build` **lolos**.
API dan sebagian task build/typecheck menggunakan cache Moon karena inputnya
belum berubah; suite worker dijalankan ulang. Setelah `graphify-out/` dimasukkan
ke `.gitignore`, lint root juga dapat berjalan sampai selesai. Warning lama
Biome/TypeScript router masih muncul tanpa menggagalkan pemeriksaan.

Verifikasi tetap lokal. Tidak ada PR produksi yang diperbaiki atau di-merge oleh
sesi audit ini. Jalur cepat Dependabot dengan CI yang hijau tetap tersedia untuk
bump asli tanpa hasil push agent; ini bukan kewajiban AI review untuk semua PR.
Kebijakan lama untuk pin toolchain, batas timeout, dan penutupan PR manusia yang
stale dengan CI merah masih berlaku.

## Perapian pesan

Pesan dashboard, laporan worker, notifikasi Discord, komentar PR, setup GitHub,
login, pemeliharaan, dan sinkronisasi dirapikan dalam bahasa Inggris. Gaya yang
dipakai: sentence case, status singkat, alasan yang konkret, dan langkah berikutnya
bila proses berhenti. Profil copy: `ui` dan `message`, level `standard`.

Perubahan yang paling terlihat:

- Dashboard memakai label Queued, Reviewing, Completed, dan Failed. Nilai status
  API tetap sama; Completed berarti review selesai, bukan PR sudah di-merge.
- Pesan review menyebut commit saat ini. Pesan repair membedakan belum dimulai,
  gagal selesai, tidak membuat commit, dan menunggu CI.
- Pesan approval dan merge memakai bahasa yang tenang dan tidak meneriakkan
  keberhasilan. Notifikasi menampilkan identitas PR lebih dulu.
- Halaman detail membedakan review yang antre, berjalan, dan selesai tanpa konten.
- Pesan login menjelaskan apa yang gagal dan kapan perlu menghubungi administrator.
- Pesan lockfile menyebut pemeriksaan kemungkinan masalah; tidak lagi menyatakan
  lockfile pasti stale hanya karena CI gagal.
- Pesan stale CI menyebut umur PR. Kode mengukur umur PR, bukan durasi kegagalan CI.

Penanda review, SHA, `[INFRA]`, perintah Dependabot, status API, dan teks yang
menjadi input parser dipertahankan. Tes yang mengharapkan pesan literal disesuaikan
untuk kata-kata baru; oracle tindakan dan keputusan worker tetap diperiksa.

Pemeriksaan `unslop-text` atas batch 93 perubahan wording: **0 error**, 66 warning.
Placeholder 24/24 dan angka 9/9 dipertahankan. Warning ditinjau: sebagian besar
berasal dari pesan log yang lebih eksplisit, kata berkapital yang dianggap nama,
dan perubahan bentuk negasi. Pesan yang menyebut Hermes secara tidak konsisten
menjadi AI repair; singkatan SHA pada pesan awam menjadi commit. Pemisah em dash
masih digunakan pada laporan, sehingga skor slop batch tetap tinggi; skor clarity
batch juga belum membaik. Perapian ini memprioritaskan ketepatan status dan makna,
bukan klaim bahwa semua teks mendapat skor lint yang bersih.

Verifikasi: `pnpm check` lolos dengan **1.157 tes**, typecheck dan lint lolos;
`pnpm build` lolos. Setelah koreksi terakhir pada pesan umur PR, 115 tes pipeline
dijalankan ulang dan lolos. Tidak ada pesan yang dikirim ke GitHub atau Discord
oleh sesi perapian ini.
