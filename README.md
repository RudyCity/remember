# remember

**Persistent memory untuk AI agent, bisa di-script dengan [Rune](https://rune-rs.github.io/).**

`remember` menyimpan apa yang agent pelajari antar sesi — fakta tentang user,
event yang terjadi, prosedur, dan catatan sementara — dalam satu store JSON
di disk. Host-nya Rust; perilakunya bisa ditulis dan diubah lewat script
`.rn` tanpa perlu recompile host.

Tanpa API key, tanpa layanan eksternal, tanpa database server: cukup satu
binary dan satu file JSON.

## Fitur

- **4 jenis memory** — `episodic` (event sesi), `semantic` (fakta user/dunia),
  `procedural` (cara melakukan sesuatu), `working` (catatan sementara, bisa
  kedaluwarsa pakai TTL).
- **Persisten otomatis** — setiap perubahan langsung tertulis ke file JSON;
  memory tetap ada setelah proses mati atau script selesai. Vektor embedding
  dihitung saat ingest (default) dan ikut tersimpan, jadi recall pertama di
  proses baru sudah terindeks penuh.
- **Recall berbasis skor** — token yang cocok di tag berbobot lebih besar dari
  di konten, ditambah importance, recency decay, dan access count. Memory yang
  sering di-recall makin kuat posisinya.
- **Scriptable dengan Rune** — logika agent (kapan menyimpan, apa yang
  diprioritaskan, mana yang dilupakan) ditulis di file `.rn` dan dijalankan di
  VM Rune yang di-embed host, dengan API `mem_*` yang sudah terinstall.
- **Multi-agent** — setiap entry ditempel ID agent pembuatnya, jadi beberapa
  agent bisa berbagi satu file memory.
- **Multi-tenant** — `--tenant alice` mengisolasi memory ke file store
  tersendiri; satu binary melayani banyak user/project/agent tanpa saling
  melihat. MCP HTTP mendukung auth per-tenant + kuota tulis via `tokens.json`.
- **Server MCP** — `remember serve` memasang memory ini sebagai tools MCP
  (add/recall/multi-hop/list/get/forget/supersede/consolidate/stats) di
  Claude Desktop atau klien MCP lain — lewat stdio atau HTTP dengan bearer
  token — semuanya scoped per tenant.
- **Konsolidasi** — `remember consolidate` mendistilasi klaster episode yang
  mirip jadi fakta semantic lalu supersede asalnya (bi-temporal, tanpa hapus).
- **Refleksi terjadwal** — `remember reflect` = konsolidasi + prune entry
  superseded yang tua dalam satu pass, dengan `--dry-run`; siap untuk cron.
  Server stdio maupun HTTP bisa menjalankannya otomatis di background
  (`serve --reflect-every-secs N`), dengan jadwal per-tenant `schedule.json`.
- **Subscribe per-entry** — `resources/subscribe` + SSE filter
  `?subscribe=memory://<tenant>/<id>` memberi notifikasi `created` /
  `superseded` / `deleted` per entry lewat stream, sesuai spec MCP.
- **Dedup tulis** — `add` teks yang mirip (cosine ≥ 0,92, diatur
  `REMEMBER_DEDUP_COS`) me-merge tag ke entry lama alih-alih menduplikasi.
- **Multi-hop recall** — pertanyaan majemuk dipecah per hop dan hasilnya
  digabung; entry yang menjawab lebih dari satu hop naik peringkat. Di MCP,
  `remember_recall` mendeteksi pertanyaan majemuk secara otomatis.
- **Export/import JSONL** — backup, migrasi antar mesin, dan merge store;
  idempoten dengan `--on-conflict skip`, sinkron konten dengan `overwrite`.
- **Aman antar-proses** — save memakai advisory file lock + read-merge-write,
  jadi CLI dan server bisa menulis ke store yang sama tanpa kehilangan tulisan.
- **Audit log** — `REMEMBER_AUDIT=1` merekam semua mutasi (CLI, Rune, stdio,
  HTTP) ke JSONL append-only, dengan seq berlanjut lintas restart dan
  replay untuk disaster recovery.
- **Skala besar (SQLite)** — `--features sqlite` + path `.db`: incremental
  UPSERT + WAL, FTS5 prefilter, hapus entry ikut membersihkan index.
- **Ringan** — dependensi inti hanya `rune` 0.14.2 + `rune-modules` 0.14.2
  (scripting) dan `serde`/`serde_json` (persistensi); HTTP MCP butuh
  `--features mcp-http` (axum/tokio).

## Build

Butuh Rust ≥ 1.88 (MSRV Rune 0.14).

```sh
cargo build --release   # binary di target/release/remember
cargo run -- --help     # atau langsung target/debug/remember --help
cargo test              # 4 unit test + 2 integration test
```

## Quick start

```sh
# Simpan dua memory
remember add "User prefers concise answers in Indonesian" \
  --kind semantic --tag preference,user --importance 0.9
remember add "Deploy every Friday after tests pass" \
  --kind procedural --tag deploy

# Recall yang relevan dengan query
remember recall "user preference concise"
```

Output-nya:

```
remembered m_6b1f9e11_0_b50520bc [semantic]
remembered m_6b1f9e11_0_1e7f89a8 [procedural]
[semantic] User prefers concise answers in Indonesian [preference, user]  (m_6b1f9e11_0_b50520bc, agent=main-agent, score=8.75)
```

ID yang dihasilkan berbentuk `m_<timestamp>_<urutan>_<sidik>`. Entry yang tidak
punya token cocok dengan query tidak akan muncul di hasil recall (skor
recency/importance saja tidak cukup).

Lalu jalankan contoh script agent-nya:

```sh
remember run scripts/agent_example.rn
```

## Referensi CLI

```
remember [--db PATH] [--agent ID] [--tenant ID] <command> [args]

Commands:
  add      <text...> [--kind K] [--tag a,b] [--importance 0..1] [--ttl SECONDS]
  recall   <query...> [--kind K] [--limit N]
  list     [--kind K] [--limit N]
  get      <id>
  forget   <id>
  stats
  serve    [--tenants-root DIR] [--tenant ID]   MCP server di stdio
  tenants  list | delete <id>                   Kelola tenant
  run      <script.rn>
```

| Command | Fungsi |
|---|---|
| `add <text...>` | Simpan satu memory. Alias lama `remember` tetap diterima. Near-duplikat (cosine ≥ 0,92) di-merge; `--no-dedup` memaksa simpan. |
| `recall <query...>` | Cari memory yang cocok, terurut skor tertinggi. Kosongkan query untuk yang terbaru saja — gunakan `list` untuk itu. `--multi-hop` memecah pertanyaan majemuk jadi sub-query dan menggabungkan buktinya. |
| `list` | Tampilkan entry terbaru dulu. |
| `get <id>` | Tampilkan satu entry utuh berdasarkan id (termasuk speaker/tanggal kejadian). |
| `forget <id>` | Hapus satu entry berdasarkan ID (terlihat di output `recall`/`list`). |
| `stats` | Total entry dan jumlah per jenis. |
| `ingest <chat.jsonl>` | Masukkan percakapan: satu turn JSON per baris (`speaker`, `content`, `date?` YYYY-MM-DD/unix, `tags?`). `--window N` membundel tetangga, `--dates` menempel tanggal ke teks terindeks. Turn jadi episodic dengan tag speaker + `dia_id`. |
| `embed-sessions` | Hitung dan simpan satu vektor per sesi (tag `session:`), untuk fusion level-sesi. |
| `consolidate` | Distil klaster episode jadi fakta semantic + supersede asalnya (lihat [Konsolidasi](#konsolidasi-memory)). |
| `export <path.jsonl>` | Tulis semua entry (opsional `--kind K`) sebagai JSONL — satu JSON per baris, termasuk embedding, terurut id. |
| `import <path.jsonl>` | Muat entry JSONL hasil `export`. `--on-conflict skip` (default) menjaga entry lokal; `overwrite` menimpanya. |
| `serve` | Jalankan server MCP di stdio (lihat bagian di atas). |
| `tenants list/delete` | Kelola tenant multi-tenant. |
| `run <script.rn>` | Jalankan script Rune (script harus mendefinisikan `pub fn main()`). |

Opsi:

| Flag / env | Default | Arti |
|---|---|---|
| `--db PATH` / `$REMEMBER_DB` | `./data/memory.json` | File JSON penyimpanan. |
| `--agent ID` / `$AGENT_ID` | `main-agent` | ID yang ditempel ke entry baru. |
| `--tenant ID` / `$REMEMBER_TENANT` | — | Scope perintah ke store tenant `<tenants-root>/<ID>.json` (abaikan `--db`). |
| `--tenants-root DIR` / `$REMEMBER_TENANTS_ROOT` | `./data/tenants` | Direktori file store per tenant (dipakai `--tenant`, `serve`, `tenants`). || `--kind K` | `episodic` saat `add` | `episodic` \| `semantic` \| `procedural` \| `working`. |
| `--tag a,b` | — | Tag, pisahkan koma; boleh diulang. Tag ikut diskoring saat recall. |
| `--importance 0..1` | `0.5` | Seberapa penting entry ini (dijepit ke rentang 0–1). |
| `--ttl SECONDS` | — | Entry kedaluwarsa setelah sekian detik; cocok untuk `working`. Entry kedaluwarsa dibuang otomatis saat store dimuat/di-query. |
| `--limit N` | `5` (`recall`), `20` (`list`) | Jumlah hasil maksimum. |

Flag global (`--db`, `--agent`) harus ditulis **sebelum** subcommand.
Nilai lama `$AGENT_MEMORY_DB` masih diterima sebagai fallback untuk `--db`.

## Cara recall bekerja

1. Query dan konten di-tokenisasi (lowercase, pisah non-alphanumeric, kata
   umum bahasa Inggris/Indonesia seperti "yang", "dan", "the" dibuang).
2. Skor per entry:
   - **BM25** atas token konten (+token speaker bila ada): token langka (IDF tinggi) yang cocok menyumbang lebih besar; token yang muncul di hampir semua entry hampir tidak berpengaruh
   - token query cocok di **tag**: bonus +1,5 per token
   - **cosine** × 2,0 dari provider embedding yang dipilih `--embedding`: default `hash` (feature-hashing lokal), atau `gemma-q4` — EmbeddingGemma 300M 4-bit lokal (fitur `embeddings`)
   - **importance** × 0,5, **recency** meluruh eksponensial terhadap waktu kejadian (umur 30 hari ≈ ×0,37), dan bonus kecil dari **access count**
3. Entry lolos bila ada token yang cocok, atau kemiripan embedding ≥ 0,55 (kecuali query kosong).

**Tokenisasi** memakai lowercasing + stemming ringan (plural `-s/-ies/-es`,
past tense `-ed`, progressive `-ing`, adverb `-ly`, dengan pembatalan konsonan
ganda), jadi `prefer` cocok dengan `preferred`, `run` dengan `running`, dan
`move` dengan `moved`. Stopword Inggris + Indonesia dibuang.

**Penggabungan sinyal** default adalah penjumlahan berbobot (`additive`), karena
besar-kecilnya BM25 membawa informasi penting. `REMEMBER_FUSION=rrf` mengaktifkan
Reciprocal Rank Fusion berbobot (BM25 1,0 / cosine 0,5 / tag 1,0, k=60) —
disediakan untuk eksperimen, **bukan** default, sebab pada data LoCoMo RRF
justru menurunkan Recall@5 (lihat tabel di bawah). Embedding dihitung lokal deterministik — tidak butuh model eksternal, tapi ini similaritas leksikal, bukan embedding semantik neural.
4. Entry yang ter-recall menaikkan `access_count`-nya untuk recall berikutnya.

Dedup sengaja **tidak** dilakukan: menyimpan teks yang sama dua kali membuat
dua entry. Kalau butuh dedup, lakukan di script-mu sendiri (mis. cek hasil
`mem_recall` dulu sebelum `mem_remember`).

## Export / import JSONL

Backup, migrasi antar mesin, dan penggabungan store:

```sh
# Semua entry (termasuk embedding yang sudah dihitung)
remember export backup.jsonl
remember --tenant work export work-backup.jsonl

# Hanya satu kind
remember export facts.jsonl --kind semantic

# Muat ke store lain / mesin lain
remember --db restored.json import backup.jsonl
# Bentrok id: --on-conflict skip (default, entry lokal menang)
#          atau --on-conflict overwrite (entry impor menang)
```

Import yang sama diulang bersifat idempoten dengan `skip` (0 entry ditulis
lagi). Embedding dibawa utuh bila modelnya sama, jadi store yang diimpor
tidak perlu menghitung ulang vektor.

## Konsolidasi memory

`remember consolidate` meniru konsolidasi memori: entry episodic/working yang
mirip (cosine ≥ threshold, default 0,62) diklaster, tiap klaster didistilasi
jadi **satu fakta semantic** (`--llm` memakai LLM dari env `REMEMBER_LLM_*`;
tanpa flag itu ringkasan extractive lokal), lalu entry asalnya di-**supersede**
— tidak ada yang dihapus, recall titik-waktu masih bisa melihat episode asal.

```sh
remember consolidate [--threshold 0.62] [--max-clusters 10] [--session-scoped] [--llm]
                     [--dry-run]
remember --tenant work consolidate --session-scoped --llm
```

Ingest percakapan dulu, lalu konsolidasi jadi satu alur yang lazim:

```sh
remember ingest chat.jsonl --window 1 --dates   # turn jadi episodic + tag session:
remember consolidate --threshold 0.1 --llm      # distil jadi fakta semantic
```

Turn yang berurutan dengan waktu kejadian sama otomatis diberi tag
`session:<n>` saat ingestion, jadi `--session-scoped` membatasi klaster ke
satu sesi, dan `embed-sessions`/fusion level-sesi bekerja langsung.

## Refleksi terjadwal (maintenance pass)

`remember reflect` adalah pass pemeliharaan yang cocok dijalankan berkala
(cron / Task Scheduler):

```sh
# cron harian 03:00:
0 3 * * * remember --tenant work reflect --threshold 0.3 --llm --prune-after-days 30
```

Dua langkah dalam satu pass:
1. **Konsolidasi** — sama dengan `consolidate` (klaster → fakta → supersede).
2. **Prune** — hard-delete entry yang sudah di-supersede lebih dari
   `--prune-after-days` lalu (default 30; `never` = tanpa hard-delete).
   Riwayat bi-temporal terjaga di jendela itu; recall titik-waktu tetap
   benar untuk jendela yang dipertahankan.

Opsi lain: `--no-consolidate` (hanya prune), `--dry-run` (pratinjau tanpa
mengubah apa pun, melaporkan berapa yang akan di-prune dan di-konsolidasi).

Dari MCP, tool yang setara adalah `remember_reflect` (argumen `threshold`,
`prune_after_days`, `dry_run`, `tenant`). Server bisa menjalankan pass ini
otomatis di background:

```sh
# HTTP: task tokio tiap N detik
remember serve --http --reflect-every-secs 21600
# stdio: thread OS di background (stdin loop tetap bebas)
remember serve --reflect-every-secs 3600
```

### Jadwal per-tenant (schedule.json)

Letakkan `schedule.json` di tenants-root untuk mengatur refleksi per tenant:

```json
{
  "default": {"every_secs": 3600, "threshold": 0.3},
  "alice":   {"every_secs": 0},
  "work":    {"every_secs": 600, "threshold": 0.55, "prune_after_days": 7}
}
```

- `every_secs: 0` mematikan refleksi untuk tenant itu (contoh: `alice`).
- Tenant tanpa entry mengikuti `default`; `--reflect-every-secs` hanya jadi
  fallback ketika schedule.json tidak menentukan interval.
- `threshold` dan `prune_after_days` menimpa default refleksi untuk tenant
  tersebut (tenant dengan banyak percakapan bisa pakai threshold rendah
  tanpa memengaruhi tenant lain).
- File dibaca ulang tiap pass — perubahan aktif tanpa restart. Tenant id
  yang tidak valid ditolak saat load.

Fakta hasil konsolidasi diberi tag `consolidated` dan menggabungkan tag entry
asal (tag `session:` ikut, jadi fusion level-sesi tetap bekerja). Entry yang
sudah di-supersede tidak ikut klaster berikutnya, jadi pass kedua adalah no-op.
Dari MCP, tool yang setara adalah `remember_consolidate`.

## Audit log (JSONL, append-only)

Setiap mutasi store bisa direkam ke audit log JSONL append-only dengan
nomor urut yang berlanjut lintas restart. Aktifkan dengan env
`REMEMBER_AUDIT=1`, dan cakupannya menutup semua jalur:

- **CLI / Rune script / stdio MCP / library** — audit di-hook di level
  `MemoryStore` itu sendiri, jadi setiap `add`/`forget`/`supersede`/`ingest`
  dari siapa pun tercatat ke `<store-dir>/audit/<tenant>.jsonl`.
- **MCP HTTP** — dispatcher juga merekam ke `audit/<tenant>.jsonl` di
  tenants-root (termasuk `consolidate`/`reflect`, yang di level store tidak
  terlihat sebagai satu event).

```json
{"ts":1797322840,"seq":3,"tool":"supersede","tenant":"default","entry_id":"m_...","change":"superseded","extra":{"new_id":"m_...","old_id":"m_..."}}
```

Kegagalan penulisan audit tidak memblokir mutasi (store sudah tersimpan) —
hanya dicatat ke stderr.

Log ini juga bisa **direplay**: `remember::audit::replay` membangun ulang
store dari log (id lama dipetakan ke id replay), berguna untuk disaster
recovery dan verifikasi bahwa log adalah superset dari semua mutasi store.
Lihat `remember::audit` untuk API lengkap.

## Multi-tenant

Beberapa agent / user / project bisa berbagi satu instalasi tanpa saling
melihat memory — setiap tenant punya file store sendiri di bawah satu direktori
root, jadi isolasinya total: skor recall, dedup, access count, dan rantai
supersession tidak pernah menyeberang tenant.

```sh
# Simpan dan recall dalam scope tenant (file: data/tenants/alice.json)
remember --tenant alice add "Alice prefers tea" --kind semantic
remember --tenant alice recall "tea"

# Daftar semua tenant + jumlah entry per kind
remember tenants list
#   alice  total=1  episodic:0 semantic:1 procedural:0 working:0  (data\tenants\alice.json)
#   bob    total=3  ...

# Hapus satu tenant (file store-nya ikut terhapus)
remember tenants delete alice
```

Aturan tenant id: 1–64 karakter `A-Z a-z 0-9 _ - .`, harus mulai alfanumerik —
`../evil`, `a/b`, dan nama device Windows (`con`, `nul`) ditolak, jadi id
tidak bisa keluar dari direktori root. Default root: `data/tenants/` (ubah
dengan `--tenants-root` atau env `REMEMBER_TENANTS_ROOT`). Default tenant:
`default` (env `REMEMBER_TENANT`).

## Server MCP (Model Context Protocol)

`remember serve` menjalankan server MCP — stdio (default) atau **streamable
HTTP** (JSON-RPC 2.0, protokol `2024-11-05`). Semua transport mengirim satu
request JSON per baris (stdio) atau per POST (HTTP), balasan JSON di
stdout/body, log ke stderr.

**stdio** (Claude Desktop dkk.):

```json
{
  "mcpServers": {
    "remember": {
      "command": "D:/path/to/remember.exe",
      "args": ["serve", "--tenants-root", "D:/path/to/data/tenants"],
      "env": { "REMEMBER_TENANT": "default" }
    }
  }
}
```

**HTTP** (butuh build `--features mcp-http`):

```sh
remember serve --http                       # http://127.0.0.1:7650/mcp
REMEMBER_HTTP_TOKEN=rahasia remember serve --http 0.0.0.0:7650
# refleksi terjadwal in-process: consolidate+prune tiap 6 jam:
remember serve --http --reflect-every-secs 21600
```

`GET /health` bebas auth untuk load balancer. `/mcp` menerima POST (JSON-RPC;
`initialize` menetapkan `Mcp-Session-Id`, request berikutnya wajib membawanya)
dan menjawab 202 untuk notification.

**SSE push**: `GET /mcp?tenant=<id>` membuka stream Server-Sent Events
(server-initiated, sesuai transport streamable HTTP). Subscriber langsung
menerima event `notifications/initialized` (hello), lalu satu event
`notifications/resources/updated` (`hint: "store changed"`) setiap kali tool
yang menulis (`add`, `forget`, `supersede`, `consolidate`, `reflect`) berhasil
dipanggil oleh klien mana pun — proksi/load balancer tidak memutus stream
karena keep-alive bawaan. Tanpa header sesi, stream mengirim satu event
`error` lalu selesai. Semua gate auth (`REMEMBER_HTTP_TOKEN`, `tokens.json`)
berlaku juga untuk GET.

**Subscribe per-entry**: `resources/subscribe` / `resources/unsubscribe`
dengan URI `memory://<tenant>/<entry-id>` (entry harus ada; tenant harus
di-grant token). Di sisi stream, tambahkan query `?subscribe=` berisi daftar
URI (pisahkan koma) — subscriber hanya menerima event untuk URI yang
tercantum, dengan `uri` dan `change` (`created` / `superseded` / `deleted`)
di payload:

```
GET /mcp?tenant=live&subscribe=memory://live/m_6b20f159_0_710ffa94

event: message
data: {"jsonrpc":"2.0","method":"notifications/resources/updated",
       "params":{"uri":"memory://live/m_6b20f159_0_710ffa94","change":"superseded"}}
```

### Auth per-tenant (tokens.json)

Di atas token server-wide, letakkan `tokens.json` di tenants-root untuk
memetakan token ke tenant yang boleh diakses, plus kuota tulis per tenant:

```json
{
  "alice-token": {"tenants": ["alice"], "max_entries": 1000},
  "ops-token":   {"tenants": ["alice", "bob"]}
}
```

- File dibaca ulang tiap request — token baru aktif tanpa restart.
- `tenants` kosong berarti token itu tidak bisa mengakses tenant mana pun.
- `max_entries` (opsional): `remember_add` ditolak (error `-32603`) saat
  jumlah entry tenant sudah mencapai batas; recall/list tetap bebas.
- Tenant yang di-address diambil dari argumen `tenant` tool; token yang tidak
  diberi akses ke tenant itu mendapat error `-32000`.
- Tanpa `tokens.json`, satu-satunya gate adalah `REMEMBER_HTTP_TOKEN`
  (server-wide). Keduanya bisa dipakai bersamaan.

Semua tool scoping-nya per tenant; `tenant` diambil dari argumen tool, fallback
ke env `REMEMBER_TENANT`, lalu `"default"`.

| Tool | Argumen | Fungsi |
|---|---|---|
| `remember_add` | `content`, `kind?`, `tags?`, `importance?`, `ttl_seconds?`, `tenant?` | Simpan memory; near-duplikat (cosine ≥ 0,92) di-merge, bukan diduplikasi. |
| `remember_recall` | `query`, `kind?`, `limit?`, `tenant?` | Recall hybrid, terurut skor. |
| `remember_recall_multi_hop` | `query`, `kind?`, `limit?`, `tenant?` | Recall multi-hop: pertanyaan majemuk dipecah jadi sub-query ("when did X move **and** who helped?"), hasil digabung; entry yang kena lebih dari satu hop dapat bonus. |
| `remember_list` | `kind?`, `limit?`, `tenant?` | Entry terbaru dulu. |
| `remember_get` | `id`, `tenant?` | Ambil satu entry berdasarkan id. |
| `remember_forget` | `id`, `tenant?` | Hapus satu entry. |
| `remember_supersede` | `old_id`, `new_id`, `tenant?` | Koreksi bi-temporal tanpa menghapus. |
| `remember_consolidate` | `threshold?`, `max_clusters?`, `session_scoped?`, `tenant?` | Distil klaster entry episodic/working yang mirip jadi satu fakta semantic, lalu supersede asalnya (lihat [Konsolidasi](#konsolidasi-memory)). |
| `remember_stats` | `tenant?` | Total + jumlah per kind. |
| `remember_reflect` | `threshold?`, `prune_after_days?`, `dry_run?`, `tenant?` | Pass pemeliharaan: konsolidasi + hard-delete entry superseded yang tua. |

Resource MCP: `stats://<tenant>` (via `resources/list` / `resources/read`)
berisi jumlah entry dan 10 entry terbaru tenant itu. Method lain yang
didukung: `initialize`, `ping`. Notification (`notifications/initialized`,
`cancelled`) diterima tanpa balasan; batch JSON-RPC (array of requests)
dijawab sebagai batch. Unknown tool → error tool `-32603`; unknown method →
`-32601`.

## Scripting dengan Rune

Script adalah file `.rn` dengan `pub fn main()`. Host menjalankan `main()`
di VM Rune dengan fungsi native berikut terinstall:

| Fungsi | Arti |
|---|---|
| `mem_remember(content, kind, tags, importance) -> id` | Simpan memory; langsung terpersist ke disk |
| `mem_remember_ttl(content, kind, tags, importance, ttl) -> id` | Sama, dengan TTL detik (0 = tanpa TTL) |
| `mem_ingest(speaker, content, occurred_at, tags) -> id` | Ingest satu turn percakapan (occurred_at unix; 0 = sekarang) |
| `mem_recall(query, limit) -> [MemoryHit]` | Recall semua kind, terurut skor |
| `mem_recall_kind(query, kind, limit) -> [MemoryHit]` | Sama, satu kind saja |
| `mem_recall_multi_hop(query, limit) -> [MemoryHit]` | Recall multi-hop: pertanyaan majemuk dipecah lalu digabung |
| `mem_list(limit) -> [MemoryHit]` | Entry terbaru dulu |
| `mem_forget(id) -> bool` | Hapus entry |
| `mem_supersede(old_id, new_id) -> bool` | Tandai entry lama tidak berlaku sejak entry baru |
| `mem_stats() -> [(kind, count)]` | Jumlah entry per kind |
| `mem_count() -> int` | Total entry |

`MemoryHit` adalah external struct Rune; field yang bisa dibaca script:
`id`, `agent_id`, `kind`, `content`, `tags`, `importance`, `score`,
`created_at`, `access_count`, `speaker` (pembicara asal, kosong bila tidak
ada), dan `occurred_at` (waktu kejadian, unix seconds).

Contoh (`scripts/agent_example.rn`):

```rune
pub fn main() {
    mem_remember(
        "User prefers concise answers in Indonesian",
        "semantic",
        ["preference", "user", "language"],
        0.9,
    );
    // Working memory dengan TTL 1 jam:
    mem_remember_ttl("Draft budget numbers", "working", ["finance"], 0.5, 3600);
    // Ingest satu turn percakapan:
    mem_ingest("Alice", "Alice moved to Berlin", 0, ["life"]);

    println!("total memories: {}", mem_count());

    let hits = mem_recall("user preference language", 5);
    for hit in hits {
        println!("- [{}] {} (score: {})", hit.kind, hit.content, hit.score);
    }
}
```

Jalankan dengan `remember run scripts/agent_example.rn`; output `println!`
dari script muncul di stdout host. TTL kini tersedia dari script lewat
`mem_remember_ttl`; `mem_ingest` menandai turn dengan tag `speaker:<nama>`
otomatis.

## Library (tanpa Rune)

Store-nya juga bisa dipakai langsung dari Rust, tanpa scripting:

```rust
use remember::memory::{MemoryKind, MemoryStore};
use std::path::Path;

let mut store = MemoryStore::load(Path::new("data/memory.json"), "main-agent")?;

let entry = store.remember(
    "User prefers concise answers in Indonesian",
    MemoryKind::Semantic,
    vec!["preference".to_string(), "user".to_string()],
    0.9,
    None, // TTL dalam detik, opsional
)?;

let hits = store.recall("preference user", None, 5);
for hit in hits {
    println!("{} (score: {:.2})", hit.entry.content, hit.score);
}

store.forget(&entry.id)?;
```

## Benchmark LoCoMo / LongMemEval

Harness benchmark mengikuti pipeline standar tiga tahap (*indexing →
retrieval → reading*):

1. **Dataset publik** — LoCoMo (10 percakapan panjang, ~1.540 pertanyaan:
   multi-hop, temporal, open-domain, single-hop, adversarial) dan
   LongMemEval (500 pertanyaan, 5 tipe: single/multi-session, temporal,
   knowledge-update, abstention).
2. **Ingestion (session decomposition)** — setiap giliran bicara menjadi satu
   entry episodic terpisah dengan `speaker`, tag `dia_id`/`session:<id>`, dan
   `occurred_at` dari tanggal sesi, supaya pertanyaan temporal punya pijakan.
3. **Retrieval hybrid** — BM25 + cosine embedding lokal seperti di atas.
4. **Reading** — dua reader: `extractive` (offline, tanpa API key; jawaban =
   bukti ter-retrieve digabung, jadi skor QA-nya lantai bawah) dan `llm`
   (build dengan `--features llm`, memakai endpoint OpenAI-compatible;
   env `REMEMBER_LLM_API_KEY`/`OPENAI_API_KEY`, `REMEMBER_LLM_MODEL`,
   `REMEMBER_LLM_BASE_URL`).

```sh
cargo build --release
./target/release/remember bench \
  --dataset data/locomo10.json --format locomo \
  --reader extractive --limit-items 3 --topk 5 --out report.json

# dengan LLM reader di cloud (butuh kunci API):
cargo build --release --features llm
REMEMBER_LLM_API_KEY=... REMEMBER_LLM_MODEL=gpt-4o-mini \
  ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 5

# ... atau LLM lokal, tanpa kunci API sama sekali (endpoint localhost):
REMEMBER_LLM_BASE_URL=http://localhost:11434/v1 REMEMBER_LLM_MODEL=llama3.1:8b \
  ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 5
```

Server lokal yang kompatibel dengan format OpenAI di atas: Ollama
(`http://localhost:11434/v1`), LM Studio (`http://localhost:1234/v1`),
llama.cpp server (`http://localhost:8080/v1`), dan vLLM. Untuk endpoint
localhost, `REMEMBER_LLM_API_KEY` boleh kosong; untuk endpoint cloud
kunci wajib diisi.

Penyedia cloud yang OpenAI-compatible juga langsung bisa dipakai, misalnya
TokenRouter dengan model gratis `deepseek/deepseek-v4.1-flash-1017-free`:

```sh
export REMEMBER_LLM_BASE_URL=https://api.tokenrouter.com/v1
export REMEMBER_LLM_MODEL=deepseek/deepseek-v4.1-flash-1017-free
export REMEMBER_LLM_API_KEY=...          # jangan pernah commit nilainya
export REMEMBER_LLM_MAX_TOKENS=256       # ruang untuk token reasoning
```

Model reasoning (DeepSeek/R1-style) menghabiskan token di `reasoning_content`
sebelum menulis `content`; reader menangani ini dengan memberi `max_tokens`
(default 512, bisa diatur lewat `REMEMBER_LLM_MAX_TOKENS`), jatuh ke
`reasoning_content` bila `content` kosong, dan membuang pembungkus
`<think>...</think>`. Tanpa `max_tokens` yang cukup, jawaban bisa terpotong
kosong pada model seperti ini.

Embedding neural lokal (opsional, butuh build `--features embeddings`):

```sh
cargo build --release --features embeddings
./target/release/remember --embedding gemma-q4 bench \
  --dataset data/locomo10.json --format locomo --reader extractive --topk 5
```

`--embedding` juga bisa lewat env `REMEMBER_EMBEDDING` dan berlaku untuk
`recall` CLI maupun script Rune (`mem_recall`). Tanpa flag ini perilaku
tidak berubah: hashing lokal deterministik.

GPU lewat ONNX Runtime CUDA EP (`REMEMBER_EMBED_DEVICE=cuda`, butuh
`--features embeddings` dengan ort `cuda` + `cudart64_12.dll`/`cublas64_12.dll`
di PATH) **tidak lebih cepat di mesin uji kami** (RTX 3070 Ti Laptop):
subset LongMemEval 20 item yang sama menghabiskan 3.336 dtk di CPU dan run
CUDA tidak kunjung selesai; uji 1 item terisolasi memakan 231 dtk dengan
GPU hanya 262 MB/22% — graph EmbeddingGemma ter-partisi ke CPU. Jadi
jalur GPU yang belum terbukti adalah satu-satunya yang tersisa untuk
embedding neural, dan itu pekerjaan integrasi tersendiri.

Metrik yang dilaporkan: **retrieval Recall@k** (evidence gold — `dia_id` untuk
LoCoMo, sesi jawaban untuk LongMemEval — ada di top-k), **QA token-F1** dan
**containment** terhadap jawaban gold, latency rata-rata per pertanyaan, dan
breakdown per kategori. Dataset sample kecil untuk smoke test offline ada di
`tests/fixtures/sample_locomo.json`.

**Baseline terukur** (LoCoMo asli, 3 percakapan pertama, 497 pertanyaan,
reader extractive, top-k 5 — dijalankan saat README ini ditulis):

| Kategori | n | `hash` (sebelum stemming) | `hash` + stemming | RRF + stemming | + rerank | + qstop |
|---|---|---|---|---|---|---|
| adversarial | 112 | 0,527 | 0,562 | 0,080 | — | — |
| multi-hop | 74 | 0,405 | 0,554 | 0,351 | — | — |
| open-domain | 21 | 0,158 | 0,263 | 0,105 | — | — |
| single-hop | 200 | 0,520 | 0,555 | 0,330 | — | — |
| temporal | 90 | 0,689 | 0,744 | 0,444 | — | — |
| **keseluruhan** | **497** | **0,521** | **0,580** | **0,289** | **0,788** | **0,832** |
| all-gold Recall@5 | | 0,495 | — | — | 0,709 | 0,741 |
| QA containment | | 0,159 | 0,179 | 0,099 | — | — |
| latency / pertanyaan (hash) | | 114 ms* | 34 ms | — | — | — |

Semua baris di atas memakai ingestion per giliran bicara **kecuali** yang disebut
berikutnya. **Sliding-window ingestion** (`--window 2`: setiap entry memuat
turn itu ± 2 turn tetangga dalam sesi yang sama, semua `dia_id` ikut ter-tag)
mengubah gambarannya sepenuhnya:

| Konfigurasi (hash, additive) | Recall@5 | all-gold@5 | coverage@5 |
|---|---|---|---|
| window 0 (per turn) | 0,580 | 0,495 | 0,533 |
| window 1 | 0,798 | 0,715 | 0,753 |
| **window 2** | **0,826** | **0,745** | **0,783** |
| window 2 + dates | 0,828 | 0,747 | 0,785 |
| window 2 + gemma-q4 | 0,826 | 0,747 | 0,784 |
| window 3 | 0,808 | 0,725 | 0,763 |
| window 2 + rerank20 | 0,788 | 0,709 | 0,746 |
| window 2 + qstop | 0,832 | 0,741 | 0,783 |
| window 2 + sentences | 0,701 | 0,616 | 0,654 |
| sentences saja | 0,541 | 0,461 | 0,498 |

Window adalah tuas terbesar yang pernah diukur di project ini (+24,6 poin):
banyak pertanyaan LoCoMo jawabannya tersebar lintas turn berurutan, jadi
konteks lokal jauh lebih penting daripada unit yang presisi. Metrik ketatnya
(all-gold, coverage) ikut naik, jadi ini bukan artefak satu entry memuat
banyak `dia_id`. Sebaliknya, **memecah per kalimat justru merugikan** — konteks
percakapannya hilang. Rerank dan qstop juga tidak diadopsi: rerank turun,
qstop campur (any-hit +0,6, all-gold −0,4 — dalam margin noise).

Di atas window, EmbeddingGemma Q4 **tidak lagi menambah** Recall@5 total
(0,826 → 0,826; all-gold 0,745 → 0,747) walau komposisinya bergeser
(adversarial 0,938 dan temporal 0,900 naik terhadap konfigurasi hash
sebanding, multi-hop turun ke 0,622) dan containment QA extractive tercatat
0,272 (hash tanpa window: 0,179). Dengan latensi 840 ms/pertanyaan
(dibanding 34 ms untuk hashing ter-cache), Gemma saat ini bukan default —
ia adalah opsi yang kualitasnya sebanding dengan biaya 25× lipat.

Dua temuan yang berlawanan arah dengan dugaan awal:

1. **Stemming (tokenisasi) memberi +5,9 poin** — lebih besar daripada mengganti
   ke embedding neural (+2,2 poin). Kenaikan terbesar di `multi-hop` (+14,9) dan
   `open-domain` (+10,5), persis kategori yang banyak memakai bentuk kata
   berbeda dari query-nya.
2. **RRF justru merusak hasil** (0,580 → 0,289). Dengan sinyal semantik yang
   lemah, memeringkat-dan-menjumlah membuang informasi magnitudo BM25: di soal
   `adversarial` tidak ada token yang cocok, sehingga daftar BM25 kosong dan
   seluruh peringkat ditentukan cosine yang hampir acak. Karena itu fusion
   default tetap penjumlahan berbobot, dan RRF hanya tersedia lewat
   `REMEMBER_FUSION=rrf` untuk eksperimen.

### Full run LoCoMo dengan LLM reader (10 percakapan, 1.986 soal)

Konfigurasi terbaik dari ablasi retrieval (window=2 + dates + stemming,
additive, top-k 10) dipasangkan dengan LLM reader hosted
(DeepSeek-v4.1-flash-free via TokenRouter, prompt jawaban pendek, paralel 4,
retry + checkpoint). Hasil dari file laporan
(`data/locomo-llm-full10-top10.json`):

| Kategori | n | Recall@10 | QA F1 | Containment |
|---|---|---|---|---|
| adversarial | 446 | 0,946 | 0,826 | 0,827 |
| multi-hop | 282 | 0,770 | 0,354 | 0,202 |
| open-domain | 96 | 0,565 | 0,192 | 0,167 |
| single-hop | 841 | 0,922 | 0,670 | 0,587 |
| temporal | 321 | 0,810 | 0,391 | 0,271 |
| **keseluruhan** | **1986** | **0,871** | **0,592** | **0,515** |

all-gold Recall@10 = 0,771, evidence coverage@10 = 0,817, latensi efektif
1.238 ms/soal (paralel 4; angka latensi run lama termasuk retrieval,
run baru hanya reader — jangan dibandingkan mentah-mentah). Versi top-k 5
dari konfigurasi yang sama: Recall@5 0,806, F1 0,571, containment 0,487 —
jadi top-k 10 menaikkan QA secara konsisten (+2–3 poin, multi-hop
containment hampir 2×) dengan biaya latensi +7%.

Cara membaca dengan jujur:

- **Retrieval penuh-dataset (0,806) melampaui garis "plain search"
  komunitas (0,67–0,71)** pada metrik any-evidence. Ini kemenangan retrieval,
  bukan kemenangan QA.
- **QA belum sebanding dengan skor terbitan.** Becos melaporkan akurasi
  LLM-judge 79,7–88,8 dan MemStrata 78,25 (reference-only) — keduanya bukan
  token-F1/containment. Containment kita (semua token jawaban gold harus
  muncul verbatim) adalah metrik yang jauh lebih ketat daripada judge
  semantik: jawaban yang benar secara makna tapi berbeda bentuk akan tetap
  dinilai salah. Angka judge-equivalent kita tidak terukur dan **tidak
  boleh diklaim** dari tabel ini.
- **Pola kegagalan jelas**: adversarial beres (0,84 — reader berhasil
  abstain), single-hop lumayan, tapi **multi-hop (F1 0,299) dan temporal
  (F1 0,357) lemah meski retrieval-nya 0,67/0,76**. Di situlah pekerjaan
  berikutnya: bukan embedding, melainkan penalaran atas bukti (dan
  write-side yang menaruh fakta terpisah lebih mudah digabung).
- Eksperimen prompt step-by-step (`Final:`) pada 1 percakapan: temporal
  F1 +12,6 poin, tapi multi-hop −6,3 dan latensi +69% — hasil campur,
  tidak diadopsi sebagai default.
- Prompt *evidence-first* (daftar fakta dulu, baru `Final:`) juga ditolak:
  pada percakapan 1 judge accuracy turun 0,663 → 0,608 (multi-hop dan
  temporal sama-sama turun) dengan latensi +55%. Prompt engineering pada
  reader kelas ini sudah jenuh — bottleneck-nya kapasitas model, bukan
  format instruksi.
- **Ekstraksi fakta atomik oleh LLM saat ingestion DITOLAK**: pada
  percakapan 1, mengganti turn mentah dengan fakta hasil ekstraksi
  menurunkan Recall@20 0,909 → 0,741 dan containment multi-hop
  0,406 → 0,094. Parafrase ekstraktor merusak keselarasan kata dengan
  pertanyaan, dan window di atas fakta menutup konteks percakapan
  lebih sedikit. Flag `--extract` dipertahankan sebagai jalur
  eksperimen, default-nya mati.
- Sapuan bobot cosine hashing (0/1/2/4) dan parameter BM25 (k1 0,9–2,2,
  b 0,5–0,9) pada subset 3 percakapan: semuanya datar (±0,6 poin, dalam
  noise) — retrieval leksikal sudah jenuh di pendekatan ini.
- EmbeddingGemma Q4 pada konfigurasi pemenang (subset 3): Recall@10
  0,897 vs hashing 0,885 (+1,2; adversarial 0,973, temporal 0,933).
  Konsisten tapi kecil dan mahal latensinya, jadi tetap mode opt-in.

Kesimpulan praktis dari seluruh ablasi: urutan perbaikan yang benar adalah
**konteks ingestion (window) → tokenisasi (stemming) → bobot sinyal → baru
model embedding**, bukan sebaliknya — dan pada titik ini bottleneck-nya
bukan lagi retrieval, melainkan penalaran reader atas bukti multi-hop dan
temporal, plus write-side (ekstraksi fakta, dedup, supersession) yang
belum dikerjakan.
\*114 ms adalah build debug sebelum cache; 34 ms adalah release + cache dengan
hasil identik.

Angka QA di atas **tidak sebanding** dengan skor terbitan (≥0,8) karena
paper-paper itu memakai LLM sebagai reader, sedangkan di sini reader-nya
extractive offline. Yang dibandingkan secara adil adalah angka retrieval-nya;
dengan LLM reader, containment QA akan melonjak ke kisaran recall-nya bila
reader-nya bagus. (Latensi bench sekarang didominasi panggilan LLM reader,
bukan embedding: vektor ter-cache in-process dan bisa disimpan persisten
per-entry lewat `--embed-at-ingest`.)

**LLM-judge scoring** (`remember judge --predictions <jsonl>`): jawaban yang
disimpan bench (`--predictions-out`) dinilai YES/NO oleh model judge dengan
definisi abstention yang sama. Di percakapan 1 (top-20): **judge accuracy
0,663** vs containment 0,492 — selisihnya adalah kredit parafrase yang
memang tidak bisa diberikan metrik token. Per kategori: temporal 0,811
(containment 0,351), single-hop 0,700, adversarial 0,745 (sejalan dengan
metrik abstention 0,766), open-domain 0,615, multi-hop 0,312 (judge justru
lebih ketat dari containment — jawaban yang memuat semua token gold tapi
salah mensintesis tetep dinilai NO). Caveat keras: judge dan reader di sini
model yang sama (DeepSeek-flash), jadi ada potensi bias self-preference;
angka ini estimasi judge-equivalent, bukan pengganti protokol multi-judge
seperti Becos/Uteke.

**Hasil judge penuh (1.986 soal, top-20, judge = reader model yang sama):**

| Kategori | n | Judge accuracy |
|---|---|---|
| adversarial | 446 | 0,675 |
| multi-hop | 282 | 0,309 |
| open-domain | 96 | 0,344 |
| single-hop | 841 | 0,791 |
| temporal | 321 | 0,629 |
| **keseluruhan** | **1986** | **0,649** |
| **hanya yang bisa dijawab** | **1540** | **0,641** |

Dibandingkan dengan angka terbitan (reader+judge jauh lebih kuat, jadi ini
bukan pertarungan setara): Becos 79,7–88,8 (gpt-4o-mini) dan Uteke canonical
72,2 (Sonnet 5.5 answerer+judge, basis 1.540). Kita di **64,1%** pada basis
yang sama dengan reader/judge gratis kelas flash — tertinggal, dan urutan
kelemahannya instruktif: retrieval multi-hop kita 0,840@20 tapi judge-nya
hanya 0,309, jadi kegagalan multi-hop adalah **sintesis bukti oleh reader**,
bukan pencarian. Temporal serupa (recall 0,885, judge 0,629). Perbaikan
berikutnya yang terukur dari data ini adalah kualitas penalaran reader atas
bukti yang sudah ter-retrieve (dan, di sisi lain, abstention adversarial
0,675 vs metrik regex 0,785 — judge lebih ketat pada jawaban setengah hati).

**Cross-judge penuh** (prediksi yang sama, judge diganti ke
`z-ai/glm-5.3-flash-free`, keluarga berbeda dari reader): **0,662**
keseluruhan dan **0,660** answerable-only (single-hop 0,815, temporal
0,620, adversarial 0,670, multi-hop 0,355, open-domain 0,333) — sedikit
*lebih tinggi* dari self-judge DeepSeek (0,641), jadi tidak ada inflasi
self-preference yang material; efek ganti-judge di setup ini ±2 poin,
bukan ±8 seperti laporan Uteke antar-keluarga-judge.

**Held-out (percakapan 4–6, tidak dipakai tuning)**, konfigurasi terbaik
(additive, window=2, top-20, reader DeepSeek-flash) dinilai GLM:
**0,658 keseluruhan / 0,644 answerable-only** (single-hop 0,839,
adversarial 0,700, temporal 0,567, multi-hop 0,316, open-domain 0,156) —
konsisten dengan skor full-set 0,660, jadi tuning di percakapan 1–3 tidak
menggelembungkan hasil held-out secara material. Receipts:
`bench-results/locomo-heldout-judge-glm.json`. Reader GLM pada held-out
yang sama (dinilai DeepSeek) mencapai 0,638 answerable-only — seri dengan
reader DeepSeek (0,644), jadi menukar reader antar-model flash gratis
bukan tuasnya. Reader yang lebih kuat
(deepseek-v4-pro) dicoba di satu percakapan held-out tetapi tier gratisnya
kena 429/403 beruntun (160 error tercatat) sehingga bench tidak bisa
menyelesaikannya — batas operasional jalur gratis, bukan vonis kualitas. Reader GLM pada
item 1 (dinilai DeepSeek) mencapai 0,698 vs reader DeepSeek 0,663–0,688 —
dalam noise; menukar reader sesama kelas flash tidak menyelesaikan
multi-hop (0,375).

### LongMemEval-S (session-level, apel-ke-apel dengan Uteke)

Dataset yang sama (`longmemeval_s_cleaned.json`, 500 pertanyaan), metrik
level-sesi yang sama (entry di-collapse ke peringkat sesi): konfigurasi
hashing + window=2, retrieval saja, selesai dalam 104 detik total.

| Metrik sesi | `remember` (hash) | `remember` (BGE GPU) | `remember` (BGE SessionRrf) | Uteke v0.24.0 (Gemma+FTS5 fusion) |
|---|---|---|---|---|
| any@5 | 0,970 | 0,972 | **0,986** | 0,982 |
| strict@5 | 0,854 | 0,858 | **0,900** | 0,876 |
| coverage@5 | 0,919 | 0,923 | **0,952** | 0,942 |
| any@10 | 0,986 | 0,986 | **0,994** | 0,988 |
| strict@10 | 0,906 | 0,910 | 0,944 | 0,952 |

Pada basis 500 yang sama, SessionRrf kita melampaui Uteke di any@5,
strict@5, coverage@5, dan any@10, dan hanya tertinggal di strict@10
(0,944 vs 0,952). Catatan kejujuannya: dataset cleaned yang sama, tapi
unit retrieval kita tetap entry yang di-collapse ke sesi (budget 50 entry
diperiksa untuk membentuk peringkat sesi), bukan index per-sesi seperti
mereka — dan di LoCoMo, di mana bukti adalah turn, SessionRrf yang sama
justru kalah dari additive (held-out 0,864 vs 0,882). Fusion sesi menang
di benchmark yang buktinya berbentuk sesi; fusion additive menang di
benchmark yang buktinya berbentuk turn. Varian session-mean (cosine ke
rata-rata vektor turn sesi, meniru embedding sesi utuh) di held-out LoCoMo
lebih buruk lagi (0,844) — mean-pooling mengencerkan sinyal turn yang
persis menjadi bukti di benchmark itu. Sebagai daftar ketiga di dalam
SessionRrf (`--sess-mean-list`, bobot 0,5 di tahap hybrid), ia menghasilkan
any@5 0,982 / strict@5 **0,906** / cov@5 0,953 / any@10 0,994 /
strict@10 0,946 / cov@10 0,976 di LME-S: strict@5 tertinggi yang pernah
kami ukur (melampaui Uteke 0,876), tetapi strict@10 tetap di bawah mereka
(0,952) — selisih 3 soal dari 500. Sebagai sinyal vektor *utama*
(`--fusion session-mean`, menggantikan max) ia justru lebih buruk
(strict@5 0,886, strict@10 0,932) dan di held-out LoCoMo 0,844 — mean
sebagai pengganti max ditolak; mean sebagai daftar tambahan setengah
bobotlah yang bekerja. Mengagregasi cosine sesi dengan **jumlah top-2**
entry (`--sess-topk 2`) juga ditolak keras: strict@5 jatuh ke 0,824 —
sesi ramai entry biasa-biasa saja jadi terangkat di atas sesi yang
memegang bukti presisi tunggal. Di held-out LoCoMo ia 0,856, di bawah
SessionRrf-max (0,864). Jadi ia kandidat konfigurasi khusus-LME, bukan
default universal.

Embedding teks sesi secara langsung (chunked, disimpan persisten di
`session_vectors`) juga tidak membantu: di held-out LoCoMo ia konfigurasi
terburuk (0,833), dan run LME-S-nya terpaksa dihentikan setelah llama-server
berulang kali crash pada batch embedding panjang (assert encoder di
n_ubatch) — jalur GPU via server embedding lokal terbukti rapuh pada
skala ini, berbeda dengan jalur mean-pool dari vektor entry yang sudah
tersimpan dan stabil selama seluruh rangkaian pengukuran.

BGE neural hanya menambah +0,2–0,4 poin di atas hashing pada benchmark ini —
BM25 atas frasa bukti yang mirip dengan pertanyaan sudah membawa hampir
semua sinyalnya. **RRF ter-truncasi juga tetap kalah** di held-out LoCoMo
(conv 4–6, BGE: additive 0,882/0,759/0,813 vs RRF 0,753/0,641/0,691), sama
seperti versi full-corpus dan versi hashing sebelumnya. RRF ala Uteke
bekerja di level *sesi/event* dengan dua daftar kurasi (vector + FTS);
RRF level-entry kita bertarung melawan duplikasi window — struktur
fusion-nya, bukan ide RRF-nya, yang tidak cocok. Additive tetap default.

Selisihnya kecil (−1,2 / −2,2 / −2,3 poin di @5) — dan mereka mencapainya
dengan embedding neural + index persisten, kita dengan hashing + BM25 +
window. Dua catatan penting:

- **Jalur Gemma kami tidak praktis untuk benchmark ini**: subset 20 item
  menghabiskan 3.336 detik (vs 5,1 detik hashing) untuk hasil identik,
  karena setiap item meng-embed ±1.150 entry window dari nol. Uteke
  meng-embed saat *insert* ke index yang persisten — di situlah celah
  arsitekturnya, bukan di modelnya. Memindahkan embedding ke waktu
  ingestion (vektor sudah bisa disimpan di entry) adalah pekerjaan
  berikutnya sebelum Gemma bisa jadi default.
- Kategori terlemah kita di LME-S adalah yang sama seperti diakui Uteke:
  kegagalan didominasi *partial recall* (strict jauh di bawah any).
  Tuas yang mereka sebut sendiri — granularitas/grouping di sisi insert —
  adalah tuas yang sama yang tersisa untuk kita. Diversitas sesi
  round-robin saat ranking (`--sess-diverse`) kami uji dan **tidak
  berpengaruh** (any@5/strict@5 identik, strict@10 +0,4) karena peringkat
  sesi dari kemunculan pertama sudah menyebar — jadi tidak diadopsi.
  Session-mean boost (`--sess-boost 2`, cosine ke rata-rata vektor sesi
  sebagai bonus additive) juga hanya +0,4 strict@5 atas additive BGE
  (0,862 vs 0,858) — dalam noise, tidak diadopsi. Varian session-mean di
  dalam SessionRrf (cosine sesi dari rata-rata vektor entry, bukan max)
  menghasilkan any@5 0,982 / strict@5 0,886 / coverage@5 0,945 — tepat
  menyamai any@5 Uteke dan melampaui strict@5 mereka (0,876), tapi tetap
  di bawah SessionRrf-max (0,900) dan strict@10 (0,932 vs 0,952).
  Mean-pooling adalah pendekatan tengah yang tidak memenangkan benchmark
  mana pun secara meyakinkan.

### Posisi vs sistem terbitan (jujur, belum apples-to-apples)

Skor LoCoMo terbitan berikut memakai LLM reader + LLM judge, sehingga
**tidak sebanding langsung** dengan Recall@5 kita. Dicatat di sini supaya
targetnya eksplisit, bukan supaya diklaim sudah tercapai:

| Sistem (terbitan) | Skor LoCoMo yang dilaporkan | Kondisi |
|---|---|---|
| Becos | 79,7 (prompt pendek) – 88,8 (step-by-step) | reader gpt-4o-mini; baseline whole-conversation 73,0–77,5 pada kondisi sama |
| Becos | 83,2 | reader gpt-4.1-mini; whole-conversation 83,1 (praktis seri) |
| MemStrata | 78,25 reference-only / 90,91 source-aware (kategori 1–4) | reader Qwen lokal 27B Q4, langit-langit bukti 24.000 token |

Peringatan dari paper Becos itu sendiri: **mengganti judge saja menggeser
skor sampai 7,2 poin, mengganti prompt 9,3 poin**. Jadi siapa pun yang
melaporkan satu angka LoCoMo tanpa menyebut reader, prompt, dan judge-nya
sedang membandingkan apel dengan jeruk — termasuk kita, sampai run
LLM-reader penuh dijalankan dan dilaporkan dengan protokol yang sama.

## Struktur project

```
src/main.rs       CLI: add/recall/list/get/forget/stats/ingest/export/import/
                  embed-sessions/consolidate/reflect/serve/tenants/bench/run
src/memory.rs     MemoryStore: persistensi JSON terkunci, BM25+embedding hybrid
                  recall, multi-hop decomposition, TTL
src/consolidate.rs Klastering cosine + distilasi (extractive / LLM) + supersede
src/reflect.rs    Maintenance pass: konsolidasi + prune bi-temporal + dry-run +
                  scheduler bersama (thread stdio / task HTTP) + schedule.json
src/audit.rs      Audit log JSONL append-only per tenant + replay
src/tenant.rs     TenantRegistry: isolasi per tenant, validasi id anti path-traversal
src/mcp.rs        Server MCP: stdio + streamable HTTP (feature mcp-http),
                  11 tools, auth per-tenant, refleksi terjadwal in-process
src/rune_host.rs  Embed VM Rune + native module `mem_*` + MemoryHit (Any)
src/bench/        Harness benchmark: parser dataset, ingestion, reader, metrik
src/embeddings.rs Provider EmbeddingGemma 300M Q4 lokal (fitur `embeddings`)
src/lib.rs        Mengekspos modul `memory`, `consolidate`, `tenant`, `mcp`, dll.
scripts/*.rn      Contoh script agent
tests/cli.rs      Integration test CLI + Rune script + bench + tenant + MCP e2e
tests/fixtures/   Dataset LoCoMo mini untuk test offline
```

## Keterbatasan (jujur)

- Embedding default masih **leksikal** (feature-hashing); provider neural
  `gemma-q4` tersedia dengan `--features embeddings`, tetapi vektornya belum
  disimpan persisten di file store — dihitung per proses (ter-cache per teks
  dalam satu proses, ±0,1 detik per pertanyaan pada hashing untuk store
  sebesar LoCoMo). *(Pembaruan: ingestion kini menyimpan vektor secara
  default — `REMEMBER_EMBED_AT_INGEST=0` untuk mematikan — sehingga recall
  proses baru tidak perlu menghitung ulang.)*
- Store JSON sekarang **terkunci antar-proses** (advisory lock + read-merge-write
  saat save). Untuk skala besar gunakan backend SQLite
  (`--features sqlite`, file `.db`/`.sqlite`): incremental UPSERT + WAL,
  save O(perubahan) bukan O(store), dan FTS5 index yang ikut terhapus saat
  entry dihapus.
- Server MCP mendukung stdio dan streamable HTTP (satu POST per request,
  bearer token opsional); SSE push untuk GET /mcp mencakup store-changed dan
  `resources/subscribe` per-entry (`memory://<tenant>/<entry-id>` via query
  `?subscribe=`). Yang belum: persistensi subscription lintas restart server.
- Auto multi-hop di MCP `remember_recall` hanya pendeteksi "compound" lewat
  kata sambung; kalimat majemuk tanpa kata sambung tidak terpecah — gunakan
  `remember_recall_multi_hop` secara eksplisit bila perlu.
- Isolasi tenant berbasis file: `tokens.json` menyediakan auth per-tenant +
  kuota tulis untuk MCP HTTP; kuota tidak berlaku di stdio dan belum ada
  rotasi/audit log token.
- Konsolidasi tanpa `--llm` menempelkan kalimat (extractive), bukan
  parafrase; kualitas fakta bergantung pada model bila dipakai dengan LLM.
  Threshold klastering (default 0,62) harus diturunkan (mis. 0,05–0,15)
  untuk turn percakapan yang topiknya berpencar — cosine hashing antar
  turn berbeda-speaker memang rendah; `--llm` dengan threshold rendah
  adalah kombinasi yang disarankan untuk percakapan.
- Refleksi terjadwal tersedia dua cara: CLI/cron (`remember reflect`) atau
  in-process (`serve [--http] --reflect-every-secs N` — stdio memakai thread
  OS di background, HTTP task tokio), dengan jadwal per-tenant via
  `schedule.json`. Yang belum: penjadwalan in-process saat file `schedule.json`
  berubah (sekarang dibaca ulang tiap pass, cukup untuk kasus umum).
## Versi

`remember` 0.1.0 — Rust ≥ 1.88, Rune 0.14.2. Lisensi MIT (`LICENSE`).
CI (`.github/workflows/ci.yml`) menjalankan test pada feature matrix
(default / `mcp-http` / `sqlite`), plus `clippy -D warnings` dan `rustfmt`.
