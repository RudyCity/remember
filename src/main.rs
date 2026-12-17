use remember::bench;
use remember::memory::{MemoryKind, MemoryStore, Result};
use remember::rune_host;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const USAGE: &str = "\
remember — persistent memory for AI agents, scriptable with Rune (.rn)

Usage:
  remember [--db PATH] [--agent ID] [--tenant ID] [--embedding hash|gemma-q4] <command> [args]

Commands:
  add      <text...> [--kind K] [--tag a,b] [--importance 0..1] [--ttl SECONDS]
             [--no-dedup]  Store even when a near-duplicate exists
  recall   <query...> [--kind K] [--limit N] [--multi-hop]
             --multi-hop splits compound questions into sub-queries and
             merges the ranked evidence, e.g. 'X moved and who helped Y?'
  list     [--kind K] [--limit N] [--agent ID]
  get      <id>
  forget   <id>
  supersede <old-id> <new-id>   Mark old entry invalid from new entry's time
  stats
  embed-sessions   Compute and persist one vector per session (session tags)
  consolidate [--threshold F] [--max-clusters N] [--session-scoped] [--llm]
             [--dry-run]
             Distill clusters of related episodic/working memories into one
             semantic fact and supersede the originals (bi-temporal)
  reflect  [--threshold F] [--prune-after-days N|never] [--no-consolidate]
             [--dry-run]
             Maintenance pass: consolidate clusters, then hard-delete
             superseded entries older than N days (default 30). Suitable
             for cron; --dry-run previews without changing anything
  export   <path.jsonl> [--kind K]   Dump entries as JSONL (one JSON per line)
  import   <path.jsonl> [--on-conflict skip|overwrite]
             Load entries from JSONL (as written by export)
  ingest   <chat.jsonl> [--window N] [--dates]
             Ingest a conversation: one JSON turn per line with fields
             speaker, content, date? (YYYY-MM-DD or unix seconds), tags?
             Turns become episodic memories with speaker + session tags
  serve    [--tenants-root DIR] [--tenant ID] [--http[ ADDR]]
             [--reflect-every-secs N]
             Run the MCP server: stdio by default, streamable HTTP at
             http://ADDR/mcp with --http (default 127.0.0.1:7650/mcp; needs
             --features mcp-http; set REMEMBER_HTTP_TOKEN to require a
             bearer token on /mcp). --reflect-every-secs N runs a reflect
             pass in the background every N seconds (both modes); tenants
             can override or disable their own schedule via schedule.json
             in the tenants root
  tenants  list | delete <id>
             Manage tenants (one store file each under --tenants-root)
  doctor   [--json] [--tenants-root DIR]
             Offline self-checks: store integrity, supersession chains,
             tenant files, audit seq continuity, tokens/subscriptions/
             schedule files. Exit 1 when anything fails; --json emits the
             findings as a JSON object for CI
  auth     list | grant <token> <tenant[,tenant...]> | revoke <token>
         | rotate <old-token> [new-token]
             Manage tokens.json: per-tenant access grants + write quotas.
             Tokens gate MCP HTTP (bearer) and stdio (env REMEMBER_TOKEN)
  judge    --predictions PATH [--reader llm] [--parallel N] [--out PATH]
             Score saved bench predictions with an LLM judge (YES/NO per question)
  bench    --dataset PATH [--format locomo|longmemeval] [--reader extractive|llm]
             [--topk N] [--limit-items N] [--limit-questions N] [--out PATH]
             [--window N] [--dates] [--sentences] [--rerank N] [--qstop]
             [--fusion additive|rrf] [--cos-weight F] [--tag-weight F] [--parallel N]
              [--temporal-bias F] [--multi-hop] [--reader-mode short|timeline|temporal|multi]
  run      <script.rn>        Run a Rune script with `pub fn main()`; predefines:
  compare  <report1.json> <report2.json> [...] [--key config|name]
             Side-by-side table of saved bench reports (retrieval/QA metrics)
                                  mem_remember(content, kind, tags, importance) -> id
                                  mem_remember_ttl(content, kind, tags, importance, ttl) -> id
                                  mem_ingest(speaker, content, occurred_at, tags) -> id
                                  mem_recall(query, limit)                     -> [MemoryHit]
                                  mem_recall_kind(query, kind, limit)          -> [MemoryHit]
                                  mem_recall_multi_hop(query, limit)           -> [MemoryHit]
                                  mem_list(limit)                              -> [MemoryHit]
                                  mem_forget(id)                               -> bool
                                  mem_supersede(old_id, new_id)                -> bool
                                  mem_stats()                                  -> [(kind, count)]
                                  mem_count()                                  -> int

Options:
  --db PATH      Memory file (default: $REMEMBER_DB or ./data/memory.json)
  --agent ID     Agent id stamped on new entries (default: $AGENT_ID or \"main-agent\")
  --tenant ID    Scope add/recall/list/get/forget/supersede/stats to one tenant's
                 store file under --tenants-root instead of --db.
                 Env: REMEMBER_TENANT.
  --tenants-root DIR
                 Directory holding per-tenant store files
                 (default: $REMEMBER_TENANTS_ROOT, else ./data/tenants)
  --kind K       episodic | semantic | procedural | working
  --tag a,b      Comma-separated tags (repeatable)
  --importance F 0.0..1.0 (default 0.5)
  --ttl SECONDS  Expire entry after SECONDS (mainly for --kind working)
  --embedding    hash (default, lexical) | gemma-q4 | bge-base | bge-small | http
                 (neural, local; needs --features embeddings, downloads model once;
                 http = OpenAI-compatible /embeddings endpoint, see
                 REMEMBER_EMBED_BASE_URL/MODEL; REMEMBER_EMBED_DEVICE=cuda for ORT GPU)
";

struct Args {
    db: PathBuf,
    agent: String,
    embedding: String,
    tenant: Option<String>,
    tenants_root: Option<PathBuf>,
    rest: Vec<String>,
}

fn parse_global() -> Result<Args> {
    let mut db = std::env::var_os("REMEMBER_DB")
        .or_else(|| std::env::var_os("AGENT_MEMORY_DB"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("data/memory.json"));
    let mut agent = std::env::var("AGENT_ID").unwrap_or_else(|_| "main-agent".to_string());
    let mut embedding = std::env::var("REMEMBER_EMBEDDING").unwrap_or_else(|_| "hash".to_string());
    let mut tenant = std::env::var("REMEMBER_TENANT")
        .ok()
        .filter(|t| !t.is_empty());
    let mut tenants_root = std::env::var_os("REMEMBER_TENANTS_ROOT").map(PathBuf::from);
    let mut rest = Vec::new();
    let mut iter = std::env::args().skip(1).peekable();
    // Global flags are only recognised before the command.
    while let Some(arg) = iter.peek() {
        match arg.as_str() {
            "--db" => {
                iter.next();
                db = PathBuf::from(iter.next().ok_or("--db needs a path")?);
            }
            "--agent" => {
                iter.next();
                agent = iter.next().ok_or("--agent needs an id")?;
            }
            "--embedding" => {
                iter.next();
                embedding = iter
                    .next()
                    .ok_or("--embedding needs a name (hash|gemma-q4)")?;
            }
            "--tenant" => {
                iter.next();
                tenant = Some(iter.next().ok_or("--tenant needs an id")?);
            }
            "--tenants-root" => {
                iter.next();
                tenants_root = Some(PathBuf::from(
                    iter.next().ok_or("--tenants-root needs a dir")?,
                ));
            }
            "--help" | "-h" | "help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            _ => break,
        }
    }
    rest.extend(iter);
    Ok(Args {
        db,
        agent,
        embedding,
        tenant,
        tenants_root,
        rest,
    })
}

type SplitArgs = (Vec<String>, Vec<(String, String)>);

/// Split command args into (positionals, flags). Boolean flags are recorded
/// with value "true" and consume nothing; every other flag takes the next arg.
fn split_flags(args: &[String]) -> Result<SplitArgs> {
    const BOOLEAN_FLAGS: &[&str] = &[
        "dates",
        "qstop",
        "sentences",
        "extract",
        "sess-diverse",
        "sess-mean-list",
        "embed-at-ingest",
        "sess-embed-direct",
        "sess-bm25-text",
        "no-dedup",
        "multi-hop",
        "multi_hop",
        "json",
        "session-scoped",
        "llm",
        "dry-run",
        "no-consolidate",
    ];
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(name) = arg.strip_prefix("--") {
            if let Some(eq) = name.find('=') {
                let (n, v) = name.split_at(eq);
                flags.push((n.to_string(), v[1..].to_string()));
                i += 1;
                continue;
            }
            if BOOLEAN_FLAGS.contains(&name) {
                flags.push((name.to_string(), "true".to_string()));
                i += 1;
                continue;
            }
            let value = if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                args[i + 1].clone()
            } else {
                return Err(format!("flag --{name} needs a value").into());
            };
            flags.push((name.to_string(), value));
            i += 2;
        } else {
            positional.push(arg.clone());
            i += 1;
        }
    }
    Ok((positional, flags))
}

fn flag<'a>(flags: &'a [(String, String)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

fn parse_kind(flags: &[(String, String)]) -> Result<Option<MemoryKind>> {
    match flag(flags, "kind") {
        Some(v) => Ok(Some(MemoryKind::parse(v)?)),
        None => Ok(None),
    }
}

fn parse_limit(flags: &[(String, String)], default: usize) -> Result<usize> {
    match flag(flags, "limit") {
        Some(v) => Ok(v
            .parse::<usize>()
            .map_err(|_| format!("invalid --limit '{v}'"))?),
        None => Ok(default),
    }
}

fn print_entry(id: &str, agent: &str, kind: &str, content: &str, tags: &[String], extra: &str) {
    let tags = if tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tags.join(", "))
    };
    println!("[{kind}] {content}{tags}  ({id}, agent={agent}{extra})");
}

fn build_embedder(name: &str) -> Result<Arc<dyn remember::memory::Embedder>> {
    match name {
        "hash" => Ok(Arc::new(remember::memory::HashingEmbedder)),
        "gemma-q4" | "bge-base" | "bge-small" => {
            #[cfg(feature = "embeddings")]
            {
                Ok(Arc::new(remember::embeddings::GemmaQ4Embedder::with_model(
                    name,
                )?))
            }
            #[cfg(not(feature = "embeddings"))]
            {
                Err(format!("{name} embedding needs a rebuild with --features embeddings").into())
            }
        }
        "http" => {
            #[cfg(feature = "embeddings")]
            {
                Ok(Arc::new(remember::embeddings::HttpEmbedder::from_env()?))
            }
            #[cfg(not(feature = "embeddings"))]
            {
                Err("http embedding needs a rebuild with --features embeddings".into())
            }
        }
        other => Err(format!(
            "unknown --embedding '{other}' (hash|gemma-q4|bge-base|bge-small|http)"
        )
        .into()),
    }
}

fn build_reader(name: &str, mode: Option<&str>) -> Result<Box<dyn bench::reader::Reader>> {
    if let Some(m) = mode {
        if !matches!(
            m,
            "short" | "evidence" | "steps" | "timeline" | "temporal" | "multi"
        ) {
            return Err(
                format!("unknown --reader-mode '{m}' (short|timeline|temporal|multi)").into(),
            );
        }
    }
    match name {
        "extractive" => {
            if mode.is_some_and(|m| m != "short" && m != "multi") {
                return Err("--reader-mode only applies to --reader llm".into());
            }
            Ok(Box::new(bench::reader::ExtractiveReader))
        }
        "llm" => {
            #[cfg(feature = "llm")]
            {
                let mut reader = bench::reader::LlmReader::from_env()?;
                if let Some(style) = mode
                    .filter(|m| *m != "multi")
                    .and_then(bench::reader::PromptStyle::parse)
                {
                    reader.set_style(style);
                }
                Ok(Box::new(reader))
            }
            #[cfg(not(feature = "llm"))]
            {
                Err("llm reader needs a rebuild with --features llm".into())
            }
        }
        other => Err(format!("unknown --reader '{other}' (extractive|llm)").into()),
    }
}

fn fmt_or_dash(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{:.3}", v),
        None => "—".to_string(),
    }
}

fn fmt_fixed(value: f64) -> String {
    format!("{:.3}", value)
}

fn default_tenants_root(db: &std::path::Path) -> PathBuf {
    db.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("tenants"))
        .unwrap_or_else(|| PathBuf::from("data/tenants"))
}

/// Inverse of `fmt_date`: "YYYY-MM-DD" → unix seconds (UTC, midnight).
/// Howard Hinnant's civil_from_days algorithm.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 86_400
}

fn run() -> Result<()> {
    let args = parse_global()?;
    if args.rest.is_empty() {
        print!("{USAGE}");
        return Ok(());
    }
    let command = args.rest[0].as_str();
    let cmd_args = &args.rest[1..];

    // `serve` and `tenants` operate on the tenant registry, not a single store.
    match command {
        "serve" | "tenants" => {
            let (positional, flags) = split_flags(cmd_args)?;
            let root = flag(&flags, "tenants-root")
                .map(PathBuf::from)
                .or_else(|| args.tenants_root.clone())
                .unwrap_or_else(|| default_tenants_root(&args.db));
            if command == "serve" {
                if let Some(id) = flag(&flags, "tenant").or(args.tenant.as_deref()) {
                    remember::tenant::validate_tenant_id(id)?;
                    std::env::set_var("REMEMBER_TENANT", id);
                }
                let embedder = build_embedder(&args.embedding)?;
                let registry = Arc::new(remember::tenant::TenantRegistry::new(
                    root,
                    &args.agent,
                    embedder,
                ));
                if flag(&flags, "http").is_some() {
                    #[cfg(feature = "mcp-http")]
                    {
                        let addr = flag(&flags, "http")
                            .map(str::to_string)
                            .filter(|v| !v.is_empty())
                            .unwrap_or_else(|| "127.0.0.1:7650".to_string());
                        let token = std::env::var("REMEMBER_HTTP_TOKEN")
                            .ok()
                            .filter(|t| !t.is_empty());
                        let reflect_secs = flag(&flags, "reflect-every-secs")
                            .map(|v| {
                                v.parse::<u64>()
                                    .map_err(|_| format!("invalid --reflect-every-secs '{v}'"))
                            })
                            .transpose()?;
                        let rt = tokio::runtime::Builder::new_multi_thread()
                            .enable_all()
                            .build()
                            .map_err(|e| format!("tokio runtime: {e}"))?;
                        rt.block_on(remember::mcp::http::serve(
                            registry,
                            &addr,
                            token,
                            reflect_secs,
                        ))?;
                        return Ok(());
                    }
                    #[cfg(not(feature = "mcp-http"))]
                    {
                        return Err("serve --http needs a rebuild with --features mcp-http".into());
                    }
                }
                // Stdio scheduling: --reflect-every-secs N spawns a background
                // thread (the stdin loop cannot await). schedule.json
                // per-tenant overrides apply; 0 disables scheduling.
                let reflect_secs = flag(&flags, "reflect-every-secs")
                    .map(|v| {
                        v.parse::<u64>()
                            .map_err(|_| format!("invalid --reflect-every-secs '{v}'"))
                    })
                    .transpose()?
                    .unwrap_or(0);
                let _scheduler =
                    remember::reflect::spawn_stdio_scheduler(registry.clone(), reflect_secs);
                remember::mcp::serve(registry)?;
            } else {
                let registry = remember::tenant::TenantRegistry::new(
                    root,
                    &args.agent,
                    Arc::new(remember::memory::HashingEmbedder),
                );
                match positional.first().map(String::as_str) {
                    Some("delete") => {
                        let id = positional.get(1).ok_or("tenants delete needs an id")?;
                        if registry.delete(id)? {
                            println!("deleted tenant {id}");
                        } else {
                            println!("no tenant file for {id}");
                        }
                    }
                    Some(other) if other != "list" => {
                        return Err(
                            format!("unknown tenants subcommand '{other}' (list|delete)").into(),
                        );
                    }
                    _ => {
                        let summaries = registry.list()?;
                        if summaries.is_empty() {
                            println!("no tenants under {}", registry.root().display());
                        }
                        for s in summaries {
                            let kinds = s
                                .by_kind
                                .iter()
                                .map(|(k, n)| format!("{k}:{n}"))
                                .collect::<Vec<_>>()
                                .join(" ");
                            println!(
                                "{}  total={}  {}  ({})",
                                s.id,
                                s.total,
                                kinds,
                                s.path.display()
                            );
                        }
                    }
                }
            }
            return Ok(());
        }
        "auth" => {
            // Token management for tokens.json: list / grant / revoke /
            // rotate. Rotation replaces the token key (same grants) and
            // prints the new value — the old one stops working immediately.
            let (positional, _flags) = split_flags(cmd_args)?;
            let root = args
                .tenants_root
                .clone()
                .unwrap_or_else(|| default_tenants_root(&args.db));
            let action = positional.first().map(String::as_str).unwrap_or("list");
            let mut file = remember::auth::TokenFile::load(&root)
                .ok()
                .flatten()
                .unwrap_or_default();
            match action {
                "list" => {
                    let grants = file.tokens_view();
                    if grants.is_empty() {
                        println!("no tokens in {}", root.join("tokens.json").display());
                    }
                    for (token, grant) in grants {
                        let tenants: Vec<String> = grant.tenants.iter().cloned().collect();
                        let quota = grant
                            .max_entries
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "unlimited".to_string());
                        println!(
                            "{token}  tenants=[{}]  max_entries={quota}",
                            tenants.join(",")
                        );
                    }
                }
                "grant" => {
                    let token = positional
                        .get(1)
                        .ok_or("auth grant needs <token> <tenant[,tenant...]>")?;
                    let tenants: Vec<String> = positional
                        .get(2)
                        .ok_or("auth grant needs <token> <tenant[,tenant...]>")?
                        .split(',')
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .collect();
                    for tenant in &tenants {
                        remember::tenant::validate_tenant_id(tenant)?;
                    }
                    file.grant(token, tenants.iter().cloned());
                    file.save(&root)?;
                    let seq = remember::auth::audit_token_event(
                        &root,
                        "grant",
                        token,
                        None,
                        &tenants,
                        Some("cli"),
                    );
                    match seq {
                        Ok(n) => println!("granted {token} -> {} (audit #{n})", tenants.join(",")),
                        Err(e) => {
                            println!(
                                "granted {token} -> {} (audit failed: {e})",
                                tenants.join(",")
                            )
                        }
                    }
                }
                "revoke" => {
                    let token = positional.get(1).ok_or("auth revoke needs <token>")?;
                    if file.revoke(token) {
                        file.save(&root)?;
                        let seq = remember::auth::audit_token_event(
                            &root,
                            "revoke",
                            token,
                            None,
                            &[],
                            Some("cli"),
                        );
                        match seq {
                            Ok(n) => println!("revoked {token} (audit #{n})"),
                            Err(e) => println!("revoked {token} (audit failed: {e})"),
                        }
                    } else {
                        println!("no token '{token}' to revoke");
                    }
                }
                "rotate" => {
                    let old = positional
                        .get(1)
                        .ok_or("auth rotate needs <old-token> [new-token]")?;
                    let new = positional
                        .get(2)
                        .cloned()
                        .unwrap_or_else(remember::auth::generate_token);
                    let rotated = file.rotate(old, &new);
                    if rotated {
                        file.save(&root)?;
                        let tenants: Vec<String> = file
                            .grant_for(&new)
                            .map(|g| g.tenants.iter().cloned().collect())
                            .unwrap_or_default();
                        let seq = remember::auth::audit_token_event(
                            &root,
                            "rotate",
                            old,
                            Some(&new),
                            &tenants,
                            Some("cli"),
                        );
                        match seq {
                            Ok(n) => println!("rotated {old} -> {new} (audit #{n})"),
                            Err(e) => println!("rotated {old} -> {new} (audit failed: {e})"),
                        }
                    } else {
                        return Err(format!("no token '{old}' to rotate").into());
                    }
                }
                other => {
                    return Err(format!(
                        "unknown auth subcommand '{other}' (list|grant|revoke|rotate)"
                    )
                    .into());
                }
            }
            return Ok(());
        }
        "doctor" => {
            // Offline self-diagnostics: store integrity, tenant files, audit
            // continuity, sidecar files. Read-only; exit 1 on any failure.
            let (_positional, flags) = split_flags(cmd_args)?;
            let tenants_root = args
                .tenants_root
                .clone()
                .unwrap_or_else(|| default_tenants_root(&args.db));
            let store_path = match &args.tenant {
                Some(id) => remember::tenant::tenant_path(&tenants_root, id)?,
                None => args.db.clone(),
            };
            let report = remember::doctor::run_doctor(&remember::doctor::DoctorOptions {
                store_path,
                tenants_root: Some(tenants_root),
                agent_id: args.agent.clone(),
            });
            if flags.iter().any(|(n, _)| n == "json") {
                println!("{}", report.to_json()?);
            } else {
                print!("{}", report.summary());
            }
            if report.has_failures() {
                std::process::exit(1);
            }
            return Ok(());
        }
        _ => {}
    }

    let embedder = build_embedder(&args.embedding)?;
    let mut store = match &args.tenant {
        Some(id) => {
            let root = args
                .tenants_root
                .clone()
                .unwrap_or_else(|| default_tenants_root(&args.db));
            MemoryStore::load(&remember::tenant::tenant_path(&root, id)?, &args.agent)?
        }
        None => MemoryStore::load(&args.db, &args.agent)?,
    };
    store.set_embedder(embedder.clone());

    match command {
        "add" | "remember" => {
            let (positional, flags) = split_flags(cmd_args)?;
            if positional.is_empty() {
                return Err(
                    "add needs text, e.g. `remember add \"User likes tea\" --kind semantic`".into(),
                );
            }
            let kind = parse_kind(&flags)?.unwrap_or(MemoryKind::Episodic);
            let importance: f64 = flag(&flags, "importance")
                .map(|v| v.parse().map_err(|_| format!("invalid --importance '{v}'")))
                .transpose()?
                .unwrap_or(0.5);
            let ttl: Option<u64> = flag(&flags, "ttl")
                .map(|v| v.parse().map_err(|_| format!("invalid --ttl '{v}'")))
                .transpose()?;
            let mut tags = Vec::new();
            for (name, value) in &flags {
                if name == "tag" {
                    tags.extend(
                        value
                            .split(',')
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(str::to_string),
                    );
                }
            }
            let entry = if flags.iter().any(|(n, _)| n == "no-dedup") {
                store.remember_no_dedup(
                    &positional.join(" "),
                    kind,
                    tags,
                    importance,
                    ttl,
                    None,
                    None,
                )?
            } else {
                store.remember(&positional.join(" "), kind, tags, importance, ttl)?
            };
            println!("remembered {} [{}]", entry.id, entry.kind.as_str());
        }
        "recall" => {
            let (positional, flags) = split_flags(cmd_args)?;
            let kind = parse_kind(&flags)?;
            let limit = parse_limit(&flags, 5)?;
            let hits = if flags.iter().any(|(n, _)| n == "multi-hop") {
                let cfg = remember::memory::RetrievalConfig::from_env();
                store.recall_multi_hop(&positional.join(" "), kind, limit, &cfg)
            } else {
                store.recall(&positional.join(" "), kind, limit)
            };
            if hits.is_empty() {
                println!("no memories matched");
            }
            for hit in &hits {
                let e = &hit.entry;
                print_entry(
                    &e.id,
                    &e.agent_id,
                    e.kind.as_str(),
                    &e.content,
                    &e.tags,
                    &format!(", score={:.2}", hit.score),
                );
            }
        }
        "list" => {
            let (_positional, flags) = split_flags(cmd_args)?;
            let kind = parse_kind(&flags)?;
            let limit = parse_limit(&flags, 20)?;
            let agent = flag(&flags, "agent").unwrap_or("");
            let entries = if agent.is_empty() {
                store.list(kind, limit)
            } else {
                store.list_agent(kind, limit, agent)
            };
            if entries.is_empty() {
                println!("memory is empty");
            }
            for e in &entries {
                print_entry(&e.id, &e.agent_id, e.kind.as_str(), &e.content, &e.tags, "");
            }
        }
        "get" => {
            let (positional, _flags) = split_flags(cmd_args)?;
            let id = positional.first().ok_or("get needs an id (see `list`)")?;
            match store.get(id) {
                Some(e) => {
                    let extra = match (&e.speaker, e.occurred_at) {
                        (Some(speaker), Some(when)) => format!(
                            ", speaker={speaker}, occurred={}",
                            remember::memory::fmt_date(when)
                        ),
                        (Some(speaker), None) => format!(", speaker={speaker}"),
                        (None, _) => String::new(),
                    };
                    print_entry(
                        &e.id,
                        &e.agent_id,
                        e.kind.as_str(),
                        &e.content,
                        &e.tags,
                        &format!("{extra}, created={}", e.created_at),
                    );
                }
                None => println!("no memory with id {id}"),
            }
        }
        "forget" => {
            let (positional, _flags) = split_flags(cmd_args)?;
            let id = positional
                .first()
                .ok_or("forget needs an id (see `list`)")?;
            if store.forget(id)? {
                println!("forgot {id}");
            } else {
                println!("no memory with id {id}");
            }
        }
        "supersede" => {
            let (positional, _flags) = split_flags(cmd_args)?;
            let old_id = positional
                .first()
                .ok_or("supersede needs <old-id> <new-id> (see `list`)")?;
            let new_id = positional
                .get(1)
                .ok_or("supersede needs <old-id> <new-id> (see `list`)")?;
            if store.supersede(old_id, new_id)? {
                println!("superseded {old_id} by {new_id}");
            } else {
                println!("no memory with id {old_id}");
            }
        }
        "stats" => {
            if let Some(tenant) = &args.tenant {
                println!("tenant: {tenant}");
            }
            println!("db: {}", store.path().display());
            println!("total: {}", store.len());
            for (kind, n) in store.count_by_kind() {
                println!("  {}: {n}", kind.as_str());
            }
        }
        "embed-sessions" => {
            let stored = store.embed_sessions()?;
            println!("session vectors stored: {stored}");
        }
        "export" => {
            let (positional, flags) = split_flags(cmd_args)?;
            let path = positional.first().ok_or("export needs a JSONL path")?;
            let kind = parse_kind(&flags)?;
            let file = fs::File::create(path)?;
            let mut writer = std::io::BufWriter::new(file);
            let count = store.export_jsonl(kind, &mut writer)?;
            use std::io::Write;
            writer.flush()?;
            println!("exported {count} entries to {path}");
        }
        "import" => {
            let (positional, flags) = split_flags(cmd_args)?;
            let path = positional.first().ok_or("import needs a JSONL path")?;
            let on_conflict = match flag(&flags, "on-conflict").unwrap_or("skip") {
                "skip" => remember::memory::ImportConflict::Skip,
                "overwrite" => remember::memory::ImportConflict::Overwrite,
                other => {
                    return Err(format!("unknown --on-conflict '{other}' (skip|overwrite)").into())
                }
            };
            let file = fs::File::open(path)?;
            let mut reader = std::io::BufReader::new(file);
            let written = store.import_jsonl(&mut reader, on_conflict)?;
            println!("imported {written} entries from {path}");
        }
        "ingest" => {
            let (positional, flags) = split_flags(cmd_args)?;
            let path = positional.first().ok_or(
                "ingest needs a chat file (JSONL: one turn per line, \
                 fields speaker/content/date?/tags?)",
            )?;
            let window = flag(&flags, "window")
                .map(|v| v.parse::<usize>())
                .transpose()
                .map_err(|_| "invalid --window")?
                .unwrap_or(0);
            let with_dates = flags.iter().any(|(n, _)| n == "dates");
            let mut turns = Vec::new();
            let file = fs::File::open(path)?;
            let mut lineno = 1usize;
            let mut reader = std::io::BufReader::new(file);
            loop {
                let mut line = String::new();
                let read = std::io::BufRead::read_line(&mut reader, &mut line)?;
                if read == 0 {
                    break;
                }
                lineno += 1;
                if line.trim().is_empty() {
                    continue;
                }
                let value: serde_json::Value = serde_json::from_str(&line)
                    .map_err(|e| format!("{path}:{}: {e}", lineno - 1))?;
                let speaker = value
                    .get("speaker")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let content = value
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| format!("{path}:{}: missing 'content'", lineno - 1))?
                    .to_string();
                let date = value.get("date").and_then(|v| v.as_str());
                let occurred_at = match date {
                    // Accept both "YYYY-MM-DD" and raw unix seconds.
                    Some(text) => match text.parse::<i64>() {
                        Ok(unix) => Some(unix),
                        Err(_) => {
                            let parts: Vec<i64> = text
                                .splitn(3, '-')
                                .filter_map(|p| p.parse::<i64>().ok())
                                .collect();
                            if parts.len() != 3 {
                                return Err(format!(
                                    "{path}:{}: bad date '{text}' (YYYY-MM-DD or unix seconds)",
                                    lineno - 1
                                )
                                .into());
                            }
                            Some(days_from_civil(parts[0], parts[1], parts[2]))
                        }
                    },
                    None => None,
                };
                let tags: Vec<String> = value
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|t| t.as_str())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                turns.push(remember::memory::Turn {
                    speaker,
                    content,
                    occurred_at,
                    tags,
                });
            }
            if turns.is_empty() {
                return Err(format!("{path}: no turns found").into());
            }
            let config = remember::memory::IngestConfig {
                window: window.min(5),
                with_dates,
                split_sentences: false,
                extract_facts: false,
                embed_at_ingest: remember::memory::IngestConfig::from_env().embed_at_ingest,
                session_embed_direct: remember::memory::IngestConfig::from_env()
                    .session_embed_direct,
            };
            let stored = store.ingest_turns_with(&turns, &config)?;
            println!("ingested {} turns from {path}", stored.len());
        }
        "consolidate" => {
            let (_positional, flags) = split_flags(cmd_args)?;
            let threshold = flag(&flags, "threshold")
                .map(|v| v.parse::<f32>())
                .transpose()
                .map_err(|_| "invalid --threshold")?
                .unwrap_or(0.62);
            let max_clusters = flag(&flags, "max-clusters")
                .map(|v| v.parse::<usize>())
                .transpose()
                .map_err(|_| "invalid --max-clusters")?
                .unwrap_or(10);
            let session_scoped = flags.iter().any(|(n, _)| n == "session-scoped");
            let llm: Option<std::sync::Arc<dyn remember::consolidate::LlmSummarizer>> = {
                #[cfg(feature = "llm")]
                {
                    if flags.iter().any(|(n, _)| n == "llm") {
                        Some(Arc::new(bench::reader::LlmReader::from_env()?))
                    } else {
                        None
                    }
                }
                #[cfg(not(feature = "llm"))]
                {
                    if flags.iter().any(|(n, _)| n == "llm") {
                        return Err("consolidate --llm needs a rebuild with --features llm".into());
                    }
                    None
                }
            };
            let options = remember::consolidate::ConsolidateOptions {
                threshold,
                max_clusters,
                session_scoped,
                llm,
                dry_run: flags.iter().any(|(n, _)| n == "dry-run"),
            };
            let results = remember::consolidate::consolidate(&mut store, &options)?;
            if results.is_empty() {
                println!("nothing to consolidate");
            }
            for result in &results {
                println!(
                    "consolidated {} -> {}",
                    result.source_ids.join(","),
                    result.new_entry_id.as_deref().unwrap_or("?")
                );
                println!("  fact: {}", result.fact);
            }
        }
        "reflect" => {
            let (_positional, flags) = split_flags(cmd_args)?;
            let threshold = flag(&flags, "threshold")
                .map(|v| v.parse::<f32>())
                .transpose()
                .map_err(|_| "invalid --threshold")?
                .unwrap_or(0.62);
            let prune_days = match flag(&flags, "prune-after-days") {
                Some("never") | Some("none") => None,
                Some(v) => Some(
                    v.parse::<u64>()
                        .map_err(|_| format!("invalid --prune-after-days '{v}'"))?,
                ),
                None => Some(30),
            };
            let no_consolidate = flags.iter().any(|(n, _)| n == "no-consolidate");
            let dry_run = flags.iter().any(|(n, _)| n == "dry-run");
            let options = remember::reflect::ReflectOptions {
                consolidate: !no_consolidate,
                consolidate_threshold: threshold,
                prune_superseded_after_days: prune_days,
                dry_run,
            };
            let report = remember::reflect::reflect(&mut store, &options)?;
            print!("{}", report.summary());
            if dry_run {
                println!(
                    "(dry run: nothing changed; {} prunable now, {} consolidated planned)",
                    report.prunable_later,
                    report.consolidated.len()
                );
            }
        }
        "judge" => {
            let (_positional, flags) = split_flags(cmd_args)?;
            let pred_path = flag(&flags, "predictions")
                .ok_or("judge needs --predictions PATH (JSONL from bench --predictions-out)")?;
            let raw = fs::read_to_string(pred_path)?;
            let mut records = Vec::new();
            for (lineno, line) in raw.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let record: bench::PredictionRecord = serde_json::from_str(line)
                    .map_err(|e| format!("{pred_path}:{}: {e}", lineno + 1))?;
                records.push(record);
            }
            let reader = build_reader(flag(&flags, "reader").unwrap_or("llm"), None)?;
            let parallel = flag(&flags, "parallel")
                .map(|v| v.parse::<usize>())
                .transpose()
                .map_err(|_| "invalid --parallel".to_string())?
                .unwrap_or(4)
                .max(1);
            let report = bench::judge_predictions(reader.as_ref(), &records, parallel)?;
            report.print_summary();
            if let Some(out) = flag(&flags, "out") {
                fs::write(out, serde_json::to_string_pretty(&report)?)?;
            }
        }
        "bench" => {
            let (_positional, flags) = split_flags(cmd_args)?;
            let dataset_path = flag(&flags, "dataset")
                .ok_or("bench needs --dataset PATH (locomo or longmemeval JSON)")?;
            let format =
                bench::dataset::DatasetFormat::parse(flag(&flags, "format").unwrap_or("locomo"))?;
            let parse_usize = |name: &str, default: Option<usize>| -> Result<Option<usize>> {
                match flag(&flags, name) {
                    Some(v) => Ok(Some(
                        v.parse::<usize>()
                            .map_err(|_| format!("invalid --{name} '{v}'"))?,
                    )),
                    None => Ok(default),
                }
            };
            let topk = parse_usize("topk", Some(5))?.unwrap();
            let options = bench::BenchOptions {
                topk: topk.max(1),
                limit_items: parse_usize("limit-items", None)?,
                limit_questions: parse_usize("limit-questions", None)?,
                embedder: Some(embedder.clone()),
                checkpoint: Some(
                    flag(&flags, "checkpoint")
                        .map(PathBuf::from)
                        .or_else(|| {
                            flag(&flags, "out").map(|o| PathBuf::from(format!("{o}.partial.json")))
                        })
                        .unwrap_or_else(|| PathBuf::from("bench.partial.json")),
                ),
                parallel: parse_usize("parallel", Some(1))?.unwrap().max(1),
                skip_items: parse_usize("skip-items", Some(0))?.unwrap(),
                predictions_out: flag(&flags, "predictions-out").map(PathBuf::from),
                ingest: remember::memory::IngestConfig {
                    window: parse_usize("window", Some(0))?.unwrap(),
                    with_dates: flags.iter().any(|(n, _)| n == "dates"),
                    split_sentences: flags.iter().any(|(n, _)| n == "sentences"),
                    extract_facts: flags.iter().any(|(n, _)| n == "extract"),
                    embed_at_ingest: flags.iter().any(|(n, _)| n == "embed-at-ingest")
                        || remember::memory::IngestConfig::from_env().embed_at_ingest,
                    session_embed_direct: flags.iter().any(|(n, _)| n == "sess-embed-direct")
                        || remember::memory::IngestConfig::from_env().session_embed_direct,
                },
                retrieval: {
                    let mut cfg = remember::memory::RetrievalConfig::from_env();
                    if let Some(value) = flag(&flags, "fusion") {
                        cfg.fusion = remember::memory::Fusion::parse(value)
                            .ok_or_else(|| format!("unknown --fusion '{value}' (additive|rrf)"))?;
                    }
                    if let Some(value) = flag(&flags, "cos-weight") {
                        cfg.cos_weight = value
                            .parse()
                            .map_err(|_| format!("invalid --cos-weight '{value}'"))?;
                    }
                    if let Some(value) = flag(&flags, "tag-weight") {
                        cfg.tag_weight = value
                            .parse()
                            .map_err(|_| format!("invalid --tag-weight '{value}'"))?;
                    }
                    cfg.rerank_depth = parse_usize("rerank", Some(cfg.rerank_depth))?.unwrap();
                    if flags.iter().any(|(n, _)| n == "qstop") {
                        cfg.drop_question_words = true;
                    }
                    if flags.iter().any(|(n, _)| n == "sess-diverse") {
                        cfg.session_diverse = true;
                    }
                    if flags.iter().any(|(n, _)| n == "sess-mean-list") {
                        cfg.session_mean_list = true;
                    }
                    if let Some(value) = flag(&flags, "sess-mean-weight") {
                        cfg.session_mean_weight = value
                            .parse()
                            .map_err(|_| format!("invalid --sess-mean-weight '{value}'"))?;
                    }
                    if flags.iter().any(|(n, _)| n == "sess-bm25-text") {
                        cfg.session_bm25_text = true;
                    }
                    if let Some(value) = flag(&flags, "sess-boost") {
                        cfg.session_boost = value
                            .parse()
                            .map_err(|_| format!("invalid --sess-boost '{value}'"))?;
                    }
                    if let Some(value) = flag(&flags, "sess-topk") {
                        cfg.session_topk_agg = value
                            .parse::<usize>()
                            .ok()
                            .filter(|v| *v >= 1)
                            .ok_or_else(|| format!("invalid --sess-topk '{value}'"))?;
                    }
                    if let Some(value) = flag(&flags, "temporal-bias") {
                        cfg.temporal_bias = value
                            .parse()
                            .map_err(|_| format!("invalid --temporal-bias '{value}'"))?;
                    }
                    cfg
                },
                multi_hop: flags.iter().any(|(n, _)| n == "multi-hop"),
                reader_mode: flag(&flags, "reader-mode").unwrap_or("short").to_string(),
            };
            let reader = build_reader(
                flag(&flags, "reader").unwrap_or("extractive"),
                flag(&flags, "reader-mode"),
            )?;
            // Keep the report's `reader=` config field truthful: the prompt
            // style actually used may come from REMEMBER_READER_PROMPT rather
            // than the flag, and receipts are only attributable if the config
            // line names the prompt that ran.
            #[cfg(feature = "llm")]
            let options = {
                let mut options = options;
                if options.reader_mode != "multi" {
                    if let Some(llm) = reader.as_any().downcast_ref::<bench::reader::LlmReader>() {
                        options.reader_mode = llm.style_name().to_string();
                    }
                }
                options
            };
            let raw = fs::read_to_string(dataset_path)?;
            let items = bench::dataset::load_dataset(&raw, &format)?;
            let report = bench::run_bench(&items, reader.as_ref(), &options, &format)?;
            report.print_summary();
            if let Some(out) = flag(&flags, "out") {
                fs::write(out, report.to_json()?)?;
            }
        }
        "compare" => {
            // remember compare <report1.json> <report2.json> [...] — a table
            // of the retrieval/QA metrics across saved bench reports, so an
            // ablation sweep (tbias 0/1/2/..., reader modes, fusion) can be
            // compared without opening each JSON by hand.
            let (positional, flags) = split_flags(cmd_args)?;
            if positional.len() < 2 {
                return Err("compare needs at least two bench report JSON files".into());
            }
            let key_field = flag(&flags, "key").unwrap_or("config");
            let mut rows: Vec<(String, bench::BenchReport)> = Vec::new();
            for path in &positional {
                let raw = fs::read_to_string(path)?;
                let report: bench::BenchReport =
                    serde_json::from_str(&raw).map_err(|e| format!("{path}: {e}"))?;
                let label = match key_field {
                    "config" => report.config.clone(),
                    "name" => std::path::Path::new(path)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.clone()),
                    other => {
                        return Err(format!("unknown --key '{other}' (config|name)").into());
                    }
                };
                rows.push((label, report));
            }
            let width = rows.iter().map(|(l, _)| l.len()).max().unwrap_or(7).max(7);
            println!(
                "{:<width$} {:>9} {:>9} {:>9} {:>9} {:>9}",
                "variant",
                "R@k",
                "gold@k",
                "cov@k",
                "F1",
                "contain",
                width = width
            );
            for (label, report) in &rows {
                println!(
                    "{:<width$} {:>9} {:>9} {:>9} {:>9} {:>9}",
                    label,
                    fmt_or_dash(report.retrieval_recall_at_k),
                    fmt_or_dash(report.retrieval_strict_recall_at_k),
                    fmt_or_dash(report.evidence_coverage_at_k),
                    fmt_fixed(report.qa_f1),
                    fmt_fixed(report.qa_containment),
                    width = width
                );
            }
            println!(
                "(R@k = retrieval Recall@k; gold@k = all-gold; cov@k = evidence coverage; n={})",
                rows[0].1.questions
            );
        }
        "run" => {
            let (positional, _flags) = split_flags(cmd_args)?;
            let script = positional.first().ok_or("run needs a .rn script path")?;
            let shared = Arc::new(Mutex::new(store));
            rune_host::run_script(shared, &PathBuf::from(script))?;
        }
        other => {
            eprint!("{USAGE}");
            return Err(format!("unknown command '{other}'").into());
        }
    }
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
