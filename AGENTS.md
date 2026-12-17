# AGENTS.md — remember

Panduan kerja untuk agen yang mengerjakan repo ini. Aturan di sini adalah
keputusan operator yang sudah ditetapkan — jangan dilanggar diam-diam.

## Disiplin eksekusi — WAJIB (skill `instruction-fidelity`)

Setiap turn, sebelum aksi apa pun: panggil tool `skill` dengan nama
`instruction-fidelity` (terpasang global di
`%USERPROFILE%\.agents\skills\instruction-fidelity`, SKILL.md v2.5.96)
lalu jalankan kontraknya sampai selesai. Berlaku untuk SEMUA tugas —
coding, debug, refactor, UI/UX, audit, review, delegasi subagent — bukan
hanya saat skill disebut namanya. `SKILL.md` menang bila ada konflik
dengan ringkasan ini.

1. **Deklarasi intent sekali per turn**: maksud, scope file, rencana,
   batasan (`C⁻`). Aksi destruktif/eksternal/ireversibel/mahal/shared-
   owner berhenti dan tunggu "Lanjut"; permintaan read-only atau
   eksplisit berisiko rendah langsung jalan. Langkah berikutnya dibuka
   dengan hasil tool sebelumnya (temuan/error/file:line), bukan
   deklarasi ulang.
2. **Preflight & read-before-write**: `git status` dulu — pekerjaan
   paralel aktif (lihat aturan keras no. 5) — lalu baca file sebelum
   mengedit.
3. **Diff minimal**: tanpa reformat/refactor liar, tanpa dependency baru
   yang tidak diminta.
4. **Selesaikan 100%**: semua caller, test, dan edge case in-scope;
   tidak ada `TODO`/stub, tidak memulangkan sisa pekerjaan ke operator.
5. **Bukti terminal**: build/test/CLI dengan exit code 0 sebelum klaim
   selesai; kutip output nyata, bukan penjelasan teori. `Bukti SC` 1–3
   screenshot hanya bila tugas menyentuh UI/visual/artefak render.
6. **Circuit breaker**: 2× gagal dengan akar masalah sama → stop variasi
   serupa, ganti hipotesis, atau laporkan `BLOCKED` dengan bukti terminal.
7. **Laporan ringkas**: status `DONE`/`PARTIAL`/`BLOCKED`, link file yang
   berubah, lalu Opsi C (tabel keputusan untuk tugas multi-file, 1–2
   baris untuk tugas kecil) tanpa filler.

Jangan menyalin isi skill ke repo ini — rujuk nama skill-nya saja. Update
skill: `git -C "$env:USERPROFILE\.agents\skills\instruction-fidelity" pull`.

## Identitas proyek

- Nama/brand: **`remember`** (binary dan crate, bukan `agent-memory`).
- Stack: host **Rust** + integrasi scripting **Rune**
  (https://rune-rs.github.io/). **Jangan pakai RudyLang** — operator
  secara eksplisit menolaknya.
- CLI: `add` (alias lama `remember` tetap diterima), `recall`, `list`,
  `forget`, `stats`, `run`, `bench`, `judge`, `embed-sessions`,
  `consolidate`, `serve`.
- Env DB kanonis: `REMEMBER_DB` (`AGENT_MEMORY_DB` fallback lama).
- Store default JSON; SQLite opsional via feature `sqlite` untuk path
  `*.db|*.sqlite|*.sqlite3` (entries + FTS5 porter + vektor per-entry
  dan per-sesi di `session_vectors`).
- Embedding default: hashing lokal deterministik. Neural bersifat opt-in.

## Aturan keras operator

1. **Selalu pakai model GRATIS.** Hanya model `*-free` di TokenRouter:
   - Reader utama: `z-ai/glm-5.3-flash-free`
   - Judge/alternatif: `deepseek/deepseek-v4.1-flash-1017-free`
   - `deepseek/deepseek-v4.1-flash-1214-free` juga ada di katalog free
     (2026-12-16).
   - `nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free` ada di katalog
     tapi kena 429 beruntun di free-tier — hindari.
   - Model berbayar selalu 403 `insufficient_user_quota` pada key ini
     (saldo $0.00). **Jangan** menghabiskan waktu mencobanya lagi.
   - **Status 2026-12-16: operator memberikan key TokenRouter baru yang
     valid** (lewat env var proses `REMEMBER_LLM_API_KEY`; jangan pernah
     menulis nilainya ke file/commit). Key lama sudah 401 dan dibuang.
     `/v1/models` OK (174 model), GLM free dan DeepSeek free merespons.
     Kuota berbayar/embedding API tetap $0.00.
2. **Tanpa server lokal.** Jangan menjalankan `llama-server`/Ollama untuk
   reader maupun embedding. Semua LLM/embedding eksternal lewat
   TokenRouter API (`https://api.tokenrouter.com/v1`). Jalur embedding
   API (`openai/text-embedding-3-small`) juga sedang kehabisan kuota —
   anggap terblokir sampai operator mengisi ulang.
3. **Jangan pernah menulis API key sungguhan** ke file, README, commit,
   log, atau ringkasan. Key hanya di env var proses
   (`REMEMBER_LLM_API_KEY` / `REMEMBER_EMBED_API_KEY`).
4. **Jangan klaim kemenangan keseluruhan** atas sistem besar sebelum
   bukti equal-k, full-dataset, dan protokol judge yang eksplisit.
   Laporkan kemenangan parsial apa adanya, termasuk yang kalah.
5. **Pekerjaan paralel sedang aktif di workspace yang sama**
   (terutama `src/mcp.rs`, `src/tenant.rs`, sebagian `src/audit.rs`,
   `src/auth.rs`, `src/reflect.rs`, dan perubahan di `src/main.rs` /
   `src/lib.rs` / `src/memory.rs`). Perlakukan sebagai pekerjaan
   pengguna: periksa isi/diff terkini sebelum mengedit file-file itu,
   jangan menimpa tanpa membaca.
6. **OpenRouter key (2026-12-16)**: operator memberi key OpenRouter
   (`sk-or-v1-...`, jangan pernah ditulis ke file/commit). **Hanya model
   `:free` yang boleh dipakai — model berbayar (termasuk
   `openrouter/auto`, route ke gpt-6.2-sol ± $0,005/soal bench) JANGAN
   dipakai walau kredit tersisa; perintah operator 2026-12-16.** Model
   `:free` punya **kuota harian 1000 request per key**
   (`GET /api/v1/auth/key` → `free_model_daily_requests`), reset harian
   (X-RateLimit-Reset header; terukur: tengah malam UTC berikutnya).
   GLM-5.3:free dan model free lain sering 429 upstream beruntun (shared
   pool overload). Model reasoning free butuh parameter
   `reasoning: {enabled:false, exclude:true}` agar cepat — reader
   mengirimnya saat `REMEMBER_LLM_REASONING=off`; tanpa itu ±20 s/soal
   dan jawaban bisa mendarat di field `reasoning` (reader kini
   fallback ke situ). Beberapa provider free MENOLAK field `reasoning`
   (400, mis. meta/muse-ember) — reader otomatis mengulang tanpa field itu.
   Reader kini punya fallback chain: `REMEMBER_LLM_MODEL_FALLBACK="m1,m2"`
   (rotasi saat 429/5xx, sticky ke model terakhir yang sukses).
   Receipt `locomo-conv4-nemotron35-{short,timeline}` + 
   `locomo-conv4-muse-ember-temporal` (model beda, tak sebanding) sudah
   ada; ulangi temporal/multi dengan nemotron setelah reset harian, dan
   hitung dulu budget request sebelum sweep (260 soal × retry bisa jauh
   melebihi 1000 — kejadian nyata: used=2026 dalam satu hari karena
   retry 429 dihitung penuh). **Circuit breaker kini aktif di reader**:
   3× 429 beruntun → cooldown 5 menit, request berikutnya langsung
   error tanpa menyentuh provider sampai cooldown habis (live smoke:
   11 s vs 30 s backoff penuh). Untuk sweep besar: jalankan probe
   tunggal dulu; kalau 429, tunggu reset — jangan paksa bench.
7. **TokenRouter key kedua (2026-12-16)**: operator memberi key
   TokenRouter valid (`REMEMBER_LLM_API_KEY`, jangan pernah ditulis ke
   file/commit). `z-ai/glm-5.3-flash-free` merespons (perlu
   `REMEMBER_LLM_MAX_TOKENS` ≥ 256 karena reasoning head memakan budget
   sebelum content). **Inilah reader utama untuk receipt perbandingan
   reader-mode** — GLM conv-4 short/timeline/multi receipts sudah
   memakainya, sehingga run `temporal` GLM membandingkan mode prompt
   pada reader yang SAMA. Latensi GLM ±16 s/soal (reasoning panjang) →
   260 soal parallel 4 ≈ 18 menit per mode.

## Build & bench yang aman

- Binary di `target/release/remember.exe` bisa tertimpa build paralel
  tanpa feature `llm`/`embeddings` (gejala: `llm reader needs a rebuild
  with --features llm`). Untuk bench panjang/lama selalu:
  1. `CARGO_TARGET_DIR=data/target-mine cargo build --release --features sqlite,embeddings,llm`
  2. Salin binary ke `data/bench-remember<N>.exe` (nomor menaik).
  3. Jalankan bench segera.
- Test suite: `cargo test --lib --features sqlite,embeddings,llm`
  (81 test lolos per 2026-12-16; jumlah bertambah dari pekerjaan paralel).
- Binary bench terbaru: `data/bench-remember8.exe` (retry multi-hop +
  auto-eskalasi token saat `finish_reason == "length"`). `max_tokens`
  awal tetap dari `REMEMBER_LLM_MAX_TOKENS`; bila jawaban terpotong,
  reader mengulang prompt yang sama dengan budget 2x hingga 4x budget
  awal. Ini menutup temuan 19/98 prediksi multi-hop held-out yang berupa
  dump penalaran terpotong (~900–1.100 karakter) pada cap 256 token.
- Disk D: pernah penuh total (0 GB) dan membunuh proses secara senyap —
  cek `Get-PSDrive D` sebelum run panjang; jangan menumpuk wheel/tool
  download di `data/tools/`.
- Checkpoint bench hanya muncul di Phase 3 (setelah semua jawaban satu
  item selesai di Phase 2). Absennya checkpoint ≠ macet. Progress
  mingguan tercetak tiap 50 soal ke stderr yang diredirect.

## Konfigurasi terbaik terukur (dengan receipts di bench-results/)

| Benchmark | Konfigurasi | Hasil |
|---|---|---|
| LongMemEval-S (500 q) | SessionRrf + meanlist (bobot 0,5), BGE, window=2 | strict@5 **0,906** (Uteke 0,876), strict@10 0,946 (Uteke 0,952) |
| LongMemEval-S hash | SessionRrf + meanlist, hash | strict@5 0,726, strict@10 0,792 |
| LoCoMo QA held-out conv4–6 (660 q) | additive, window=2, dates, top-20, reader GLM-free | judge GLM 0,676 overall / 0,640 answerable-only; multi-hop 25/98 |
| LoCoMo QA conv-4 (260 q) | sama, dinilai DeepSeek (cross-family) | 0,669 overall / 0,603 answerable-only |
| LoCoMo QA conv-4, dua-pass multi v2 (260 q) | additive, `--reader-mode multi --multi-hop`, max_tokens 512 + eskalasi, guard premis palsu | judge GLM **0,804** overall / 0,759 answerable-only; judge DeepSeek 0,773 / 0,719; multi-hop 17/37 |
| LoCoMo QA gabungan 660 q, dua-pass multi v2 | conv-4 pengembangan (260) + conv-5–6 evaluasi (400); bukan equal-context dengan short | judge GLM **0,792** overall / **0,742** non-adversarial; judge DeepSeek lintas-keluarga 0,764 / 0,704; multi-hop 47/98 (GLM) / 37/98 (DeepSeek) |
| LoCoMo QA conv-4, prompt-mode sweep (short/timeline/temporal) | reader GLM-free sama, judge GLM | short **0,685** > temporal 0,627 > timeline 0,623 — semua variasi prompt DITOLAK; temporal kategori sendiri 13/40 vs short 21/40 |

Perbandingan LME-S belum setara: `remember` mencakup 500 soal, Uteke
470. Bandingkan kembali pada subset yang sama. Skor LoCoMo historis
menggunakan anggaran bukti dan protokol judge yang berbeda dari sistem
terbitan. **Superioritas keseluruhan belum terbukti.**

## Hal yang sudah diukur dan DITOLAK — jangan diulang tanpa alasan baru

- RRF entry-level & RRF ter-truncasi; session-mean sebagai sinyal utama;
  `--sess-topk 2`; `--sess-bm25-text`; session diversity/boost;
  rerank; qstop; sentence-split; ekstraksi fakta sebagai pengganti turn
  (retrieval item-1 jatuh 0,909→0,741).
- Direct session embedding: terburuk di held-out LoCoMo (0,833);
  di LME-S tiga kali gagal (crash llama-server batch panjang, CPU ORT
  180 dtk/item, HTTP direct-dedup berhenti di 150/500 dengan ceiling
  strict@10 0,948).
- Prompt steps / evidence-first / **timeline** (timeline GLM conv-4:
  162/260 vs short 178/260, multi-hop 4/37 vs 7/37 — ditolak).
- Tukar reader antar-flash (DeepSeek↔GLM): dalam noise (±2 poin).
- ORT CUDA EP: tidak engage di mesin ini (GPU idle terukur, 3 jalur uji).
- Reader lokal Qwen2.5-7B: dihentikan atas arahan operator (tanpa
  server lokal), bukan vonis kualitas.

## Protokol benchmark

- Dataset: `data/locomo10.json`, `data/longmemeval_s_cleaned.json`.
- Mapping kategori LoCoMo terverifikasi: 1=multi-hop, 2=temporal,
  3=open-domain, 4=single-hop, 5=adversarial. Gold kosong diuji dengan
  **abstention**. Kategori 5 juga punya beberapa gold non-kosong; metrik
  yang mengecualikan seluruh kategori 5 harus diberi label non-adversarial.
- Jangan melaporkan percakapan yang dipakai tuning sebagai holdout.
  Untuk pembacaan v2, pisahkan conv-4 (pengembangan) dari conv-5–6 (evaluasi).
- Judge idealnya keluarga berbeda dari reader. Efek ganti-judge terukur
  ±2 poin; bias self-family GLM terukur +1,6 poin — selalu nyatakan.
- Setiap angka yang diklaim harus punya receipt JSON di `bench-results/`
  (config melekat di JSON). Perbarui `bench-results/README.md` untuk
  receipt parsial/nonstandar beserta alasannya.
- Run yang divonis mustahil-lanjut secara matematis dari checkpoint
  (mis. ceiling strict@10 < target) boleh dihentikan lebih awal —
  simpan snapshot parsialnya sebagai receipt dan catat hitungannya.

## Contoh perintah (tanpa nilai key — isi dari env operator)

```powershell
$env:REMEMBER_LLM_BASE_URL="https://api.tokenrouter.com/v1"
# $env:REMEMBER_LLM_API_KEY sudah diset operator di proses ini
$env:REMEMBER_LLM_MODEL="z-ai/glm-5.3-flash-free"
$env:REMEMBER_LLM_MAX_TOKENS="256"
./data/bench-remember<N>.exe bench --dataset data/locomo10.json --format locomo `
  --reader llm --skip-items 3 --limit-items 1 --topk 20 --window 2 --dates `
  --parallel 4 --predictions-out data/pred.jsonl --out data/report.json
```

Embedding HTTP (bila kuota tersedia): `REMEMBER_EMBED_BASE_URL`,
`REMEMBER_EMBED_MODEL`, `REMEMBER_EMBED_API_KEY`,
`REMEMBER_EMBED_CHUNK` (default 4; naikkan untuk API hosted),
`REMEMBER_EMBED_PARALLEL` (default 4).

Flag retrieval yang bisa disapu: `--cos-weight`, `--tag-weight`,
`--sess-mean-list`, `--sess-mean-weight` (default 0,5), `--sess-topk`,
`--sess-boost`, `--temporal-bias`, `--reader-mode short|timeline|multi`
(+`--multi-hop` untuk hop groups).
