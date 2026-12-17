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
  `superseded` / `deleted` per entry lewat stream, sesuai spec MCP; dengan
  `client` id, daftar subscribe tersimpan dan di-restore otomatis
  (`?client=`) lintas restart server. Stdio transport ikut push notification
  per-entry via `REMEMBER_STDIO_NOTIFY=1` (notification line di stdout).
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
  replay untuk disaster recovery; baca kembali via tool MCP
  `remember_audit` (filter tool/limit/since_seq untuk polling).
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
| `list` | Tampilkan entry terbaru dulu. `--agent ID` membatasi ke satu agent id. |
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
| `doctor` | Diagnostik offline baca-saja: integritas store (duplikat id, rantai supersede, TTL, timestamp masa depan, konten kosong, model embedding campuran, sisa `.tmp`), file tenant, kontinuitas seq audit + baris audit rusak, tokens.json/subscriptions.json/schedule.json, override env retrieval yang tidak valid, kesesuaian backend (.db vs feature sqlite), ruang disk bebas (<100 MiB = fail, <1 GiB = warning). Exit 1 bila ada yang gagal — bisa dipakai sebagai gate cron/CI. `--json` mengeluarkan findings sebagai JSON untuk dashboard CI. |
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
   - hasil recall MCP/REST menyertakan `cosine` per entry (raw similarity 0..1, dibulatkan 3 desimal) sehingga klien bisa threshold atau debug sinyal semantik tanpa re-embed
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
   Retensi dihitung dari waktu supersede, bukan tanggal kejadian.
   Entry lama tanpa catatan waktu supersede tidak dipangkas otomatis.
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
- File dibaca ulang hanya saat file berubah (fingerprint mtime+size) —
  edit `schedule.json` saat server berjalan diterapkan pada pass berikutnya
  tanpa restart, tanpa biaya baca/parse tiap pass. Tenant id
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
  tercatat ke `<store-dir>/audit/tenants/<tenant>.jsonl`.
- **MCP HTTP** — dispatcher juga merekam ringkasan ke log yang sama di
  tenants-root (termasuk `consolidate`/`reflect`, yang di level store tidak
  terlihat sebagai satu event).

```json
{"ts":1797322840,"seq":3,"tool":"supersede","tenant":"default","entry_id":"m_...","change":"superseded","extra":{"new_id":"m_...","old_id":"m_..."}}
```

Kegagalan penulisan audit tidak memblokir mutasi (store sudah tersimpan) —
hanya dicatat ke stderr.

`remember::audit::replay` bisa memutar ulang operasi yang didukung, seperti
add, forget, dan supersede. Audit log bukan pengganti backup store lengkap.
Log versi lama langsung di bawah `audit/` tidak dibaca oleh MCP. Jangan
memindahkannya ke `audit/tenants/` tanpa memverifikasi isi dan pemiliknya:
versi lama bisa mencampur data tenant atau menyimpan kredensial.

**Baca via MCP**: tool `remember_audit` mengembalikan event log satu tenant
dari kedua transport (stdio dan HTTP) — argumen `tenant`, `limit` (tail N
terbaru, default 50), `tool` (filter nama tool), dan `since_seq` (hanya event
dengan seq lebih besar, untuk polling inkremental):

```json
{"name": "remember_audit", "arguments": {"tenant": "live", "since_seq": 42, "limit": 100}}
```

Klien agent bisa mem-poll log dengan `since_seq` untuk mengikuti mutasi
secara polling tanpa membuka SSE stream.

**Push notification di stdio**: `remember serve` dengan env
`REMEMBER_STDIO_NOTIFY=1` menulis `notifications/resources/updated` ke
stdout (satu baris JSON per perubahan, interleave di antara response) untuk
setiap mutasi entry. Sesuai JSON-RPC, klien stdio memang harus menoleransi
notification yang datang di antara response — yang ini kini benar-benar
dipakai untuk push per-entry:

```
{"id":1,"result":...}                                          ← response add 1
{"jsonrpc":"2.0","method":"notifications/resources/updated",
 "params":{"uri":"memory://nt/m_...","change":"created"}}       ← push
{"id":2,"result":...}                                          ← response add 2
{"jsonrpc":"2.0","method":"notifications/resources/updated",
 "params":{"uri":"memory://nt/m_...","change":"created"}}
```

## Kelola token (auth CLI)

`remember auth` mengelola `tokens.json` dari baris perintah — tanpa edit file
manual:

```sh
remember auth grant web-token alice,work      # tenant list + (opsional kuota)
remember auth list                            # tampil semua token + grants
remember auth rotate web-token                # token baru 64-hex, lama mati seketika
remember auth revoke web-token                # hapus token
```

Rotasi mengganti kunci token dengan grants yang sama; token lama berhenti
bekerja pada request berikutnya (file dibaca ulang tiap request). Token yang
digenerate panjangnya 64 karakter hex. Token ini menggating MCP HTTP
(`Authorization: Bearer`) dan stdio (`REMEMBER_TOKEN`), dan argumen
`max_entries` di `tokens.json` bisa ditambah manual untuk kuota tulis.

Setiap perubahan token tercatat di **audit log khusus token**:
`<tenants-root>/admin-audit/auth.jsonl` — append-only, seq berlanjut lintas
restart, satu baris per grant/revoke/rotate dengan `actor: "cli"`:

```json
{"ts":1797328590,"seq":1,"action":"grant","tenants":["alice","work"],"actor":"cli"}
{"ts":1797328590,"seq":2,"action":"rotate","tenants":["alice","work"],"actor":"cli"}
{"ts":1797328614,"seq":3,"action":"revoke","tenants":[],"actor":"cli"}
```

Log baru tidak menyimpan bearer token. Batasi akses ke `audit/auth.jsonl`
versi lama dan rotasi token yang mungkin sudah terbaca. Event
`subscribe`/`unsubscribe` menyimpan label klien dan tenant di log admin.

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

**Persistensi subscription**: sertakan `"client": "<id>"` pada
`resources/subscribe`/`unsubscribe` — daftar URI tersimpan di
`<tenants-root>/subscriptions.json` (atomik, tmp+rename). Setelah server
di-restart, klien cukup membuka kembali stream dengan `?client=<id>` dan
server memuat ulang daftar URI-nya dari disk — tidak perlu subscribe ulang
satu per satu. `unsubscribe` terakhir menghapus client entry dari file.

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
- Untuk deployment bersama, set `REMEMBER_REQUIRE_TENANT_AUTH=1` agar
  server menolak akses tenant meskipun `tokens.json` tidak ada saat startup.
  Kebijakan invalid selalu ditolak. Setelah kebijakan terdeteksi, kehilangan
  file tidak membuka akses sampai server di-restart.
- Bila memakai dua token yang berbeda, kirim `X-Remember-Server-Token`
  untuk `REMEMBER_HTTP_TOKEN` dan `Authorization: Bearer` untuk token tenant.
- Di Windows gunakan ID tenant huruf kecil agar dua ID tidak menunjuk file
  yang sama. `tokens`, `subscriptions`, dan `schedule` dicadangkan.

Semua tool scoping-nya per tenant; `tenant` diambil dari argumen tool, fallback
ke env `REMEMBER_TENANT`, lalu `"default"`.

| Tool | Argumen | Fungsi |
|---|---|---|
| `remember_add` | `content`, `kind?`, `tags?`, `importance?`, `ttl_seconds?`, `id?`, `metadata?`, `agent?`, `tenant?` | Simpan memory; near-duplikat (cosine ≥ 0,92) di-merge, bukan diduplikasi. Dengan `id` eksplisit: upsert deterministik — id sama mengganti entry lama (dedup cosine dilewati). `metadata` (object) dan `agent` (attribution `agent_id`) ikut tersimpan. |
| `remember_recall` | `query`, `kind?`, `limit?`, `agent?`, `filter?`, `tenant?` | Recall hybrid, terurut skor. `agent` menyaring kolom `agent_id`; `filter` (object) menyaring metadata (subset-match). |
| `remember_recall_multi_hop` | `query`, `kind?`, `limit?`, `tenant?` | Recall multi-hop: pertanyaan majemuk dipecah jadi sub-query ("when did X move **and** who helped?"), hasil digabung; entry yang kena lebih dari satu hop dapat bonus. |
| `remember_list` | `kind?`, `limit?`, `agent?`, `filter?`, `tenant?` | Entry terbaru dulu, opsi filter `agent`/metadata. |
| `remember_get` | `id`, `tenant?` | Ambil satu entry berdasarkan id. |
| `remember_forget` | `id`, `tenant?` | Hapus satu entry. |
| `remember_forget_where` | `filter`, `tenant?` | Hapus massal semua entry yang metadata-nya memuat semua pasangan key/value filter (cascade delete per documentId/productId/sourceId). |
| `remember_forget_agent` | `agent`, `tenant?` | Hapus massal semua entry milik satu agent id. |
| `remember_clear` | `tenant?` | Kosongkan seluruh store satu tenant; kembalikan jumlah yang dihapus. |
| `remember_supersede` | `old_id`, `new_id`, `tenant?` | Koreksi bi-temporal tanpa menghapus. |
| `remember_consolidate` | `threshold?`, `max_clusters?`, `session_scoped?`, `tenant?` | Distil klaster entry episodic/working yang mirip jadi satu fakta semantic, lalu supersede asalnya (lihat [Konsolidasi](#konsolidasi-memory)). |
| `remember_stats` | `tenant?` | Total + jumlah per kind. |
| `remember_doctor` | `tenant?` | Diagnostik self-check deployment (baca-saja): integritas store, file tenant, audit, sidecar, env, ruang disk. Mengembalikan `healthy` + findings `[ok]/[warning]/[fail]` — agent di lapangan bisa mengecek kesehatan deployment tanpa akses shell. |
| `remember_audit` | `tenant?`, `limit?`, `tool?`, `since_seq?` | Baca audit log tenant (tail N terbaru; filter tool/seq untuk polling inkremental). |
| `remember_reflect` | `threshold?`, `prune_after_days?`, `dry_run?`, `tenant?` | Pass pemeliharaan: konsolidasi + hard-delete entry superseded yang tua. |

Resource MCP: `stats://<tenant>` (via `resources/list` / `resources/read`)
berisi jumlah entry dan 10 entry terbaru tenant itu. Method lain yang
didukung: `initialize`, `ping`. Notification (`notifications/initialized`,
`cancelled`) diterima tanpa balasan; batch JSON-RPC (array of requests)
dijawab sebagai batch. Unknown tool → error tool `-32603`; unknown method →
`-32601`.

## REST surface (HTTP, tanpa handshake MCP)

Untuk aplikasi (adapter Bun/Node dsb.) yang tidak butuh protokol MCP, server
HTTP (`remember serve --http`) juga memuka API plain-JSON yang sama pada
endpoint `/v1/*` — token bearer sama, aturan per-tenant auth + write quota
sama, dan semua mutasi tetap ter-audit + mendorong SSE event. Tidak ada
sesi `Mcp-Session-Id`; satu request, satu JSON balasan.

| Endpoint | Body / Query | Balasan |
|---|---|---|
| `POST /v1/memory` | `{tenant?, id?, agent?, content, kind?, tags?, importance?, metadata?, ttlSeconds?}` | Entry tersimpan (id eksplisit = upsert) |
| `POST /v1/recall` | `{tenant?, query, kind?, limit?, agent?, filter?}` | `{results: [...]}` terurut skor |
| `POST /v1/list` | `{tenant?, kind?, limit?, agent?, filter?}` | `{entries: [...]}` terbaru dulu |
| `POST /v1/forget` | `{tenant?, id}` | `{forgot: true/false}` |
| `POST /v1/forget-where` | `{tenant?, filter}` | `{deleted: n}` |
| `POST /v1/forget-agent` | `{tenant?, agent}` | `{deleted: n}` |
| `POST /v1/clear` | `{tenant?}` | `{deleted: n}` |
| `POST /v1/supersede` | `{tenant?, old_id, new_id}` | `{superseded: true/false}` |
| `POST /v1/audit` | `{tenant?, limit?, tool?, since_seq?}` | `{events: [...], log_path}` |
| `GET /v1/stats?tenant=` | — | `{total, by_kind: {...}}` |

Error REST berbentuk `{"error": "<CODE>", "message": "..."}` dengan status
HTTP yang sesuai (`400` input tidak valid, `401` token bermasalah, `403`
tenant tidak diizinkan / kuota habis). `/v1/health` dan `/health` bebas auth.

```sh
REMEMBER_HTTP_TOKEN=rahasia remember serve --http 0.0.0.0:7650

curl -X POST http://127.0.0.1:7650/v1/memory \
  -H "Authorization: Bearer rahasia" -H "Content-Type: application/json" \
  -d '{"tenant":"laris","id":"r-faq-12","agent":"sales",
       "content":"Garansi produk 30 hari","kind":"semantic",
       "metadata":{"tenantId":"t1"}}'

curl -X POST http://127.0.0.1:7650/v1/recall \
  -H "Authorization: Bearer rahasia" -H "Content-Type: application/json" \
  -d '{"tenant":"laris","query":"garansi","agent":"sales","limit":5}'
```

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

```sh
# bandingkan beberapa hasil bench secara side-by-side (ablation sweep):
remember compare tbias-base.json tbias-3.json tbias-5.json
# label per baris: --key config (default) atau --key name (nama file)
```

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

# gaya prompt reader (--features llm): short (default) | evidence | steps | timeline | temporal
# bisa lewat flag --reader-mode (timeline|temporal) atau env REMEMBER_READER_PROMPT;
# timeline mengurutkan bukti kronologis oldest-first, temporal meminta ekstraksi
# pasangan (event, date) sebelum menjawab — untuk soal temporal/multi-hop.
# Baris config laporan (reader=...) selalu mencerminkan gaya yang benar-benar jalan.
REMEMBER_READER_PROMPT=timeline ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 5
./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm \
  --reader-mode temporal --topk 5

# endpoint OpenRouter: model :free ada di sini; untuk model reasoning,
# REMEMBER_LLM_REASONING=off mematikan channel reasoning (latensi 20 s -> 1 s)
REMEMBER_LLM_BASE_URL=https://openrouter.ai/api/v1 \
REMEMBER_LLM_MODEL=nvidia/nemotron-3.5-lightning:free \
REMEMBER_LLM_REASONING=off \
  ./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm --topk 20

# dua-pass multi-hop reader: pass 1 menanyakan missing link, pass 2 menjawab
# dengan rencana itu (butuh --multi-hop agar hop groups terbentuk)
./target/release/remember bench \
  --dataset data/locomo10.json --format locomo --reader llm \
  --reader-mode multi --multi-hop --topk 20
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
GPU hanya 262 MB/22% — graph EmbeddingGemma ter-partisi ke CPU. Uji ulang
dengan BGE-base (graph BERT yang seharusnya ramah-CUDA) **dan** cuDNN 9.x
dari wheel PyPI di PATH pun sama: GPU tetap 259 MB/0% saat proses membakar
CPU multi-thread — EP-nya gagal engage secara diam-diam di build ini.
Jalur GPU yang terbukti bekerja di mesin ini hanya llama-server
(Vulkan) via HTTP, yang untuk embedding sesi langsung terbukti tidak
stabil pada batch panjang (assert encoder llama.cpp di atas 512 token).
Uji foreground definitif: BGE-base + CUDA EP + cudart/cublas 12.9 + cuDNN 9
memakan 577 dtk untuk 2 item LME dengan GPU 252 MB/0% — fallback CPU
senyap yang terukur, bukan engage yang lambat.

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

Untuk run baru, `--predictions-out` menulis ke `PATH.partial` selama run
dan mengganti `PATH` setelah selesai. Pindahkan file parsial atau pilih
output baru sebelum memulai ulang. Angka di bawah adalah hasil historis,
bukan skor ulang setelah perbaikan parser dan state retrieval.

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
- Prompt *timeline* (`--reader-mode timeline` atau `REMEMBER_READER_PROMPT=timeline`,
  --features llm): bukti diurutkan kronologis (oldest-first, stabil) sebelum
  dikirim ke model, dan prompt meminta daftar peristiwa berurutan tanggal
  sebelum `Final:`. **DITOLAK**: judge GLM 162/260 = 0,623 vs short 0,685
  (temporal 19/40 vs 21/40, multi-hop 4/37 vs 7/37) — daftar perantara
  membuat reader flash-free makin jauh dari jawaban.
- Prompt *temporal* (`--reader-mode temporal` atau
  `REMEMBER_READER_PROMPT=temporal`, --features llm): prompt meminta model
  mengekstrak pasangan `(event, date)` dari bukti, memilih pasangan yang
  menjawab pertanyaan, lalu menulis `Final: <tanggal>` tanpa boleh menebak
  tanggal. **DITOLAK**: judge GLM 163/260 = 0,627 vs short 0,685; kategori
  temporal sendiri justru 13/40 vs short 21/40 (multi-hop satu-satunya
  yang naik: 10/37 vs 7/37). Token-F1 0,527 / containment 0,427. Ekstraksi
  pasangan justru mengganggu reader flash-free; mode tetap tersedia
  sebagai flag eksperimen, default `short`.
  Receipts: `bench-results/locomo-conv4-glm53-temporal-*`.
- Reader OpenRouter (`REMEMBER_LLM_BASE_URL=https://openrouter.ai/api/v1`,
  model free `nvidia/nemotron-3.5-lightning:free`): pada conv-4 held-out
  (260 soal, retrieval sama dengan run GLM), gaya short token-F1 **0,379**
  / containment 0,254 dan gaya timeline **0,373** / 0,250 — konsisten dengan
  temuan GLM bahwa timeline tidak mengalahkan short. `REMEMBER_LLM_REASONING=off`
  mematikan channel reasoning OpenRouter dan menurunkan latensi
  ±21 s → ±0,9 s per soal; tanpa itu, model reasoning menaruh jawaban di
  field `reasoning` (kini di-fallback reader) atau menghabiskan budget di
  chain-of-thought. Receipts: `bench-results/locomo-conv4-nemotron35-*`.
  Judge LLM belum dijalankan untuk receipts ini (kuota harian habis) —
  token-F1 saja, tanpa klaim judge-equivalent. Mode `temporal` terukur
  dengan model BERBEDA (`meta/muse-ember-1.1:free`, satu-satunya free
  yang tersisa) dan hasilnya **tidak sebanding**: F1 0,040 karena model
  itu menjawab meta-language, bukan pertanyaan — receipt
  `locomo-conv4-muse-ember-temporal-*` adalah bukti infrastruktur reader,
  bukan perbandingan model. **Update 2026-12-16 (receipt final)**: key
  TokenRouter kedua dari operator membuat `z-ai/glm-5.3-flash-free` —
  reader yang SAMA dengan receipts short/timeline/multi GLM — tersedia
  lagi, dan `temporal` GLM diukur pada conv-4 (260 soal, konfigurasi
  identik: window=2, dates, top-20, parallel 4). Hasil **DITOLAK
  sebagai default**: token-F1 0,527 / containment 0,427; judge GLM
  **163/260 = 0,627** vs short 0,685 — dan di kategori temporal sendiri
  justru **lebih buruk** (13/40 vs short 21/40; multi-hop naik 10/37
  vs 7/37, di luar itu turun). Ekstraksi pasangan (event, date) justru
  mengganggu reader flash-free, konsisten dengan pola bahwa semua
  variasi prompt (steps/evidence/timeline/temporal) kalah dari `short`
  — bottleneck kapasitas model, bukan format instruksi. Mode
  `temporal` tetap tersedia sebagai flag eksperimen, default tetap
  `short`. Receipts: `bench-results/locomo-conv4-glm53-temporal-*`.
- **Reader model fallback** (`REMEMBER_LLM_MODEL_FALLBACK="m1,m2"`): saat
  429/5xx, reader berotasi ke kandidat berikutnya dan model yang terakhir
  sukses menjadi sticky; HTTP 400 yang menolak field `reasoning` diatasi
  di dalam request (field dibuang, request langsung diulang). Status code
  diproses manual (`http_status_as_error(false)`), jadi 429/400/5xx
  sampai ke logika retry, bukan memutus bench. Ini yang membuat run
  temporal muse-ember di atas selesai meski primary rate-limited.
- **Circuit breaker kuota** (reader, 2026-12-16): 3× 429 beruntun
  meng-arms cooldown 5 menit — request berikutnya error seketika tanpa
  menyentuh provider, melindungi kuota harian free (1000 request/key)
  dari badai retry (tercatat: 2.026 request dalam sehari, mayoritas 429).
  Live smoke: run gagal dalam 11 s, bukan 30 s backoff penuh. Untuk
  sweep besar, jalankan probe tunggal dulu; kalau 429, tunggu reset —
  jangan paksa bench.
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
- **Dekomposisi multi-hop** (`--multi-hop`, pecah kueri majemuk jadi
  sub-query lalu gabungkan): **DITOLAK oleh ablasi** pada subset 3 —
  retrieval multi-hop identik (0,635 → 0,635 di top-5; 0,784 → 0,784 di
  top-20) di semua konfigurasi (dengan dan tanpa temporal-bias), kategori
  lain malah turun ±1 poin. Menegaskan diagnosis: 0,635 (top-5) adalah
  ceiling retrieval leksikal kategori multi-hop, bukan masalah dekomposisi
  kueri — bukti dua-hop memang ter-retrieve (0,840@20) dan kegagalannya
  ada di sintesis reader. Flag dipertahankan untuk eksperimen retrieval
  lain (mis. dataset yang buktinya tersebar jauh), default mati.
- **Bias temporal kueri** (`--temporal-bias F` / `REMEMBER_TEMPORAL_BIAS`,
  default 0 = mati): bila kueri menyebut tahun (dan/atau nama bulan),
  entry yang `occurred_at`-nya jatuh di jendela itu mendapat bias penuh F
  dan tetangga bulannya mendapat falloff linear satu bulan.
  **Ablasi subset 3 percakapan** (window=2, top-5, reader extractive,
  497 soal): overall Recall@5 naik **0,826 → 0,844** (bias 5), all-gold@5
  **0,745 → 0,764**, coverage@5 **0,783 → 0,801** — kurva naik cepat lalu
  saturasi (b1 0,836, b2 0,840, b3 0,842, b5/b8 0,844), tanpa penurunan di
  seluruh rentang dan latensi setara. Per kategori: single-hop +4,0,
  adversarial +0,8, temporal +1,1; multi-hop/open-domain datar (kueri
  mereka jarang menyebut tanggal). **Held-out (percakapan 4–6)
  mengkonfirmasi**: overall 0,818 → 0,829 (+1,1), temporal +2,2,
  open-domain +3,1, dan tidak ada kategori yang turun. Konfigurasi top-10
  yang dipakai run LLM-reader penuh juga naik: overall 0,883 → 0,891,
  all-gold 0,788 → 0,796. Paling besar yang
  pernah diukur di retrieval project ini sejak window — diadopsi sebagai
  rekomendasi `--temporal-bias 5` untuk beban kerja percakapan
  bertanggal; default tetap 0 agar perilaku terukur tidak berubah diam-diam.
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
menyelesaikannya — batas operasional jalur gratis, bukan vonis kualitas.
Percobaan ulang pada paralel 1 pun gagal permanen dengan 403 dari gateway:
reader di atas kelas flash tidak tersedia pada kunci/tier ini (semua
model berbayar di katalog TokenRouter menjawab 403
`insufficient_user_quota` pada kunci ini; hanya tiga model `*-free` yang
bisa dipakai). Reader lokal Qwen2.5-7B-Instruct Q4_K_M sempat diprobe
(prefill 7.259 token dalam 5,5 dtk, generasi 12 token/218 ms) tetapi
run-nya dihentikan atas arahan operator untuk memakai API TokenRouter
saja, tanpa server lokal. Reader **GLM-5.3-flash-free** pada item
held-out yang sama (percakapan ke-4, skip 3, 260 soal, top-20,
window=2, dates) mencapai token-F1 0,569 / containment 0,531 (reader
DeepSeek pada item yang sama: 0,565 / 0,450), dan dinilai DeepSeek
(keluarga berbeda): **0,669 overall / 0,603 answerable-only** —
per kategori: adversarial 0,885, single-hop 0,793, temporal 0,525,
open-domain 0,364, multi-hop 0,189. Retrieval item ini Recall@20 0,904.
Receipts: `bench-results/locomo-heldout-conv4-glm53-{report,judge-deepseek}.json`
dan predictions-nya. Pembanding apel-ke-apel pada item yang sama:
prediksi reader DeepSeek dinilai GLM mencapai 166/260 = 0,638 overall /
0,608 answerable-only (multi-hop 7/37 dan temporal 21/40 identik dengan
reader GLM) — selisih judge pun ±2 poin, jadi tukar reader sesama kelas
flash-free tetap dalam noise, dan multi-hop tetap bottlenecknya.
Set held-out 660 soal kemudian dilengkapi dengan reader GLM yang sama
pada percakapan ke-5–6 (400 soal, token-F1 0,587 / containment 0,620).
Judge DeepSeek-nya gagal dua kali karena 429 free-tier (parallel 4 dan
1), jadi penilaian akhir memakai GLM sebagai judge — dengan caveat
self-family yang terukur di conv-4 sebesar +1,6 poin overall dibanding
judge DeepSeek (0,685 vs 0,669). Gabungan 660 soal (judge GLM):
**0,676 overall / 0,640 answerable-only** — adversarial 126/160,
single-hop 236/280, temporal 53/90, multi-hop 25/98, open-domain 6/32.
Receipts: `bench-results/locomo-heldout-conv56-glm53-*`. Gaya prompt
**timeline** (konteks kronologis + daftar event sebelum jawaban) diuji
pada percakapan ke-4 dengan judge yang sama dan **ditolak**: overall
162/260 vs gaya short 178/260, multi-hop 4/37 vs 7/37, temporal 19/40
vs 21/40, token-F1 0,496 vs 0,569 — daftar event perantara hanya
membuat reader flash-free makin jauh dari jawaban akhir (receipts:
`locomo-heldout-conv4-glm53-timeline-*`). Reader Nemotron-30B-free sempat dicoba dan kena
429 beruntun di free-tier sehingga ditinggalkan. Reader GLM pada
item 1 (dinilai DeepSeek) mencapai 0,698 vs reader DeepSeek 0,663–0,688 —
dalam noise; menukar reader sesama kelas flash tidak menyelesaikan
multi-hop (0,375).

**Reader dua-pass multi-hop** (`--reader-mode multi --multi-hop`: pass 1
menanyakan missing link per hop, pass 2 menjawab dengan rencana + bukti
dikelompokkan per sub-query; GLM-5.3-flash-free, `max_tokens=512`,
retry 5x + auto-eskalasi token 2x–4x saat `finish_reason=length`) diuji
pada held-out conv-4 (260 q) dan **memperbaiki semua kategori
answerable** dibanding short single-pass: judge GLM **188/260 = 0,723
overall / 0,749 answerable-only** (short: 178/260 = 0,685 / 0,623);
multi-hop **15/37** (short 7/37), temporal **33/40** (21/40), single-hop
96/111 (93/111), open-domain 5/11 (3/11). Judge DeepSeek lintas-keluarga
mengonfirmasi: **183/260 = 0,704 overall / 0,724 answerable-only** (short
174/260 = 0,669 / 0,603); multi-hop 12/37, temporal 33/40. Token-F1
0,502 / containment 0,458 (turun dari 0,569 / 0,531 karena jawaban lebih
ringkas). Biaya: latensi 15,5 dtk/soal (vs ~0,8 dtk single-pass).
**Regresi adversarial**: 39/61 vs 54/61 — model mengoreksi premis palsu
(“itu Joanna, bukan Nate…”) alih-alih abstain, dan judge mengharapkan
abstention. Receipts: `bench-results/locomo-heldout-conv4-glm53-multi-*`.
Aturan prompt pass 2 lalu ditambah larangan mengoreksi premis palsu
(v2) dan diuji ulang pada conv-4 yang sama. Conv-4 adalah data pengembangan
untuk v2, bukan holdout independen. **v2 menyelesaikan regresi
tanpa mengorbankan keuntungan**: judge GLM **209/260 = 0,804 overall /
0,759 answerable-only** (adversarial pulih 58/61, multi-hop **17/37**,
temporal 30/40, single-hop 100/111), judge DeepSeek lintas-keluarga
**201/260 = 0,773 overall / 0,719 answerable-only** (multi-hop 13/37,
temporal 29/40). Token-F1 0,574 / containment 0,535 (setara baseline
short). Latensi tetap ~15 dtk/soal. Receipts:
`bench-results/locomo-heldout-conv4-glm53-multi-v2-*`. Angka conv-4 ini
tidak membuktikan keunggulan atas Uteke: split, anggaran konteks, dan
protokol judge belum disamakan.

Hasil terpisah untuk conv-5–6 dengan reader dua-pass v2 yang sama
(conv-5–6: 400 q, judge GLM **314/400 = 0,785** — adversarial 94/99,
multi-hop **30/61**, temporal 34/50, single-hop 151/169, open-domain
5/21; token-F1 0,620 / containment 0,600) dibanding **268/400 = 0,670**
untuk short (judge GLM yang sama). **Gabungan 660 soal (pengembangan + evaluasi)
(judge GLM): 523/660 = 0,792 overall / 0,742 answerable-only** —
adversarial 152/160, single-hop 251/280, multi-hop **47/98**, temporal
64/90, open-domain 9/32. Dibanding baseline short single-pass pada
gabungan yang sama dan judge yang sama (0,676 overall / 0,640
answerable / multi-hop 25/98), dua-pass v2 menambah **+11,6 poin
overall / +10,2 poin answerable / +22 soal multi-hop**. Judge DeepSeek lintas-keluarga
mengonfirmasi gabungan: **504/660 = 0,764 overall / 0,704
answerable-only** (multi-hop 37/98, temporal 62/90) — selisih judge
GLM vs DeepSeek pada set yang sama ±2,9 poin, konsisten dengan bias
self-family yang terukur sebelumnya. Latensi ~11,5–15 dtk/soal.
Caveat: multi-hop memakai bukti per sub-query dan dua panggilan, bukan
konteks yang sama dengan short. Delta adalah hasil perubahan pipeline,
bukan ablation reader dengan anggaran bukti sama. Receipts:
`bench-results/locomo-heldout-conv56-glm53-multi-v2-*`.

### LongMemEval-S (session-level, cakupan pertanyaan berbeda)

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

Angka `remember` mencakup 500 soal; angka Uteke mencakup 470 karena
tidak memasukkan 30 soal abstention. Perlu skor ulang pada subset yang
sama untuk menyimpulkan menang atau kalah. Selain itu,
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
kami ukur. Selisih terhadap Uteke bukan perbandingan pada soal yang sama.
Sebagai sinyal vektor *utama*
(`--fusion session-mean`, menggantikan max) ia justru lebih buruk
(strict@5 0,886, strict@10 0,932) dan di held-out LoCoMo 0,844 — mean
sebagai pengganti max ditolak; mean sebagai daftar tambahan setengah
bobotlah yang bekerja. Bobot daftar mean itu kini bisa disapu lewat
`--sess-mean-weight` (default tetap 0,5 — semua receipts lama terukur
dengan nilai itu): pada jalur hashing LME-S penuh ia praktis tanpa efek
(strict@10 0,794/0,796/0,792/0,790/0,786 untuk bobot 0/0,25/0,5/1,0/1,7 —
monoton turun), mengikuti lemahnya sinyal mean dari vektor hash. Jalur
neural pengganti server lokal via API (`openai/text-embedding-3-small`
di TokenRouter, chunk request kini configurable lewat
`REMEMBER_EMBED_CHUNK`) sempat menjawab satu probe (1536d) sebelum
kuotanya habis (`403 insufficient_user_quota`, saldo $0.00) — smoke
bench-nya dihentikan di retry 403, jadi penutupan strict@10 lewat
embedding API yang lebih kuat menunggu kuota/kredensial. BM25 atas teks sesi gabungan (`--sess-bm25-text`,
DF level-sesi menggantikan max-entry) juga ditolak: pada 300 soal pertama
strict@5 0,763 / strict@10 0,877, dan secara matematis mustahil mencapai
0,952 di strict@10 dari titik itu — run dihentikan di sana dan snapshot
parsialnya disimpan sebagai receipt. Penggantian sinyal leksikal ke level
sesi mengencerkan presisi entry yang justru membawa kemenangan di @5. Mengagregasi cosine sesi dengan **jumlah top-2**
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
tersimpan dan stabil selama seluruh rangkaian pengukuran. Percobaan
direct-session kedua (truncasi 300 char, batch 4, server -ub 2048) juga
tidak praktis: checkpoint pertamanya (50 soal) baru tercapai setelah
±35 menit — ±42 dtk/item, sekitar 19× lebih lambat dari jalur
additive-BGE — throughput HTTP per-request membuat direct session
embedding tidak praktis pada skala benchmark ini dengan stack yang
tersedia, dan run-nya dihentikan di sana. Diagnosis lanjutan: teks sesi
direct dibangun dari entry window yang menduplikasi tiap turn sampai 5×,
sehingga chunk yang di-embed sebagian besar duplikat dan turn tengah
terbobot berlebih dalam mean-pooling. `embed_sessions_mode` kini
meng-dedup baris transkrip per sesi (urutan pertama dipertahankan):
smoke-test CPU ORT BGE-small 20 item yang sebelumnya 3.608 dtk menjadi
tidak lagi relevan, dan jalur HTTP GPU terukur 10,9 dtk/item pada smoke
2 item (0 fallback). Run LME-S penuh direct-dedup (fusion session-mean)
dihentikan pada checkpoint 150 soal: strict@5 0,720 / strict@10 0,827 —
secara matematis strict@10 maksimal 0,948 dari titik itu (di bawah Uteke
0,952), dan strict@5 mustahil mencapai 0,906 tanpa 345/350 soal tersisa
sempurna. Snapshot parsialnya disimpan sebagai receipt
(`bench-results/longmemeval-s-bge-direct-dedup-partial150.json`).
Direct-session embedding dengan demikian tertutup untuk ketiga kalinya:
duplikasi window bukan penyebab kegagalannya — representasi sesi dari
mean-pooling vektor entry yang sudah terpersist tetap yang terbaik
terukur.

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
  menghasilkan any@5 0,982 / strict@5 0,886 / coverage@5 0,945, tetap
  di bawah strict@5 SessionRrf-max (0,900) pada set 500 soal.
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
  `?subscribe=`), dengan persistensi lintas restart via `subscriptions.json`
  (`?client=` untuk restore).
- Auto multi-hop di MCP `remember_recall` hanya pendeteksi "compound" lewat
  kata sambung; kalimat majemuk tanpa kata sambung tidak terpecah — gunakan
  `remember_recall_multi_hop` secara eksplisit bila perlu.
- Isolasi tenant berbasis file: `tokens.json` menyediakan auth per-tenant +
  kuota tulis di kedua transport — MCP HTTP memakai bearer token, stdio
  memakai env `REMEMBER_TOKEN`; kelola token dengan `remember auth`
  (list/grant/revoke/rotate; rotate menghasilkan token 64-hex baru dan token
  lama berhenti bekerja seketika), dan setiap perubahan tercatat di
  `admin-audit/auth.jsonl` dengan seq berlanjut.
- `remember doctor` memeriksa kesehatan deployment secara offline (baca-saja):
  integritas store (duplikat id, `superseded_by` menggantung, TTL belum
  dipangkas, smoke recall, timestamp masa depan, konten kosong, model
  embedding campuran, sisa `.json.tmp` dari save yang crash), file tenant
  yang gagal dimuat, kontinuitas seq audit (gap = warning) + baris audit
  yang gagal di-parse, parse tokens.json/subscriptions.json/schedule.json,
  dan sanity env: override retrieval yang tidak valid
  (`REMEMBER_FUSION=bogus`, `REMEMBER_COS_WEIGHT=abc`, dst. — runtime
  diam-diam memakai default) dilaporkan `fail`, path `.db` tanpa
  `--features sqlite` dilaporkan `fail`, dan ruang disk bebas pada volume
  store: <100 MiB `fail` (disk penuh pernah membunuh proses secara senyap
  di mesin ini), <1 GiB `warning`. Exit 1 bila ada temuan `fail`; output
  `[ok]/[warning]/[fail]` per pemeriksaan, atau `--json` untuk konsumsi
  CI/dashboard. Tool MCP `remember_doctor` mengekspos hasil yang sama ke
  agent di lapangan (tanpa akses shell) dengan field `healthy` + findings.
  Ini alat diagnostik, bukan perbaikan otomatis — tidak ada file yang
  diubah.
- Konsolidasi tanpa `--llm` menempelkan kalimat (extractive), bukan
  parafrase; kualitas fakta bergantung pada model bila dipakai dengan LLM.
  Threshold klastering (default 0,62) harus diturunkan (mis. 0,05–0,15)
  untuk turn percakapan yang topiknya berpencar — cosine hashing antar
  turn berbeda-speaker memang rendah; `--llm` dengan threshold rendah
  adalah kombinasi yang disarankan untuk percakapan.
- Refleksi terjadwal tersedia dua cara: CLI/cron (`remember reflect`) atau
  in-process (`serve [--http] --reflect-every-secs N` — stdio memakai thread
  OS di background, HTTP task tokio), dengan jadwal per-tenant via
  `schedule.json`. File dibaca ulang otomatis saat berubah (fingerprint
  mtime+size), termasuk saat server berjalan — sudah diverifikasi dengan
  smoke: edit threshold 0,62 → 0,3 di tengah jalan mengubah perilaku
  konsolidasi pada pass berikutnya.
## Versi

`remember` 0.1.0 — Rust ≥ 1.88, Rune 0.14.2. Lisensi MIT (`LICENSE`).
CI (`.github/workflows/ci.yml`) menjalankan test pada feature matrix
(default / `mcp-http` / `sqlite`), plus `clippy -D warnings` dan `rustfmt`.
