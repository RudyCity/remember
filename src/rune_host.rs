use crate::memory::{MemoryKind, MemoryStore, ScoredEntry};
use rune::alloc::Vec as RuneVec;
use rune::runtime::{VmError, VmResult};
use rune::termcolor::{ColorChoice, StandardStream};
use rune::{Any, ContextError, Diagnostics, Module};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Value returned to Rune scripts by the recall/list functions.
#[derive(Debug, Any)]
pub struct MemoryHit {
    #[rune(get, set)]
    pub id: String,
    #[rune(get, set)]
    pub agent_id: String,
    #[rune(get, set)]
    pub kind: String,
    #[rune(get, set)]
    pub content: String,
    #[rune(get, set)]
    pub tags: RuneVec<String>,
    #[rune(get, set)]
    pub importance: f64,
    #[rune(get, set)]
    pub score: f64,
    #[rune(get, set)]
    pub created_at: i64,
    #[rune(get, set)]
    pub access_count: i64,
    #[rune(get, set)]
    pub speaker: String,
    #[rune(get, set)]
    pub occurred_at: i64,
}

fn rune_tags(tags: &[String]) -> RuneVec<String> {
    let mut out = RuneVec::new();
    for tag in tags {
        let _ = out.try_push(tag.clone());
    }
    out
}

impl From<&ScoredEntry> for MemoryHit {
    fn from(hit: &ScoredEntry) -> Self {
        let e = &hit.entry;
        Self {
            id: e.id.clone(),
            agent_id: e.agent_id.clone(),
            kind: e.kind.as_str().to_string(),
            content: e.content.clone(),
            tags: rune_tags(&e.tags),
            importance: e.importance,
            score: hit.score,
            created_at: e.created_at,
            access_count: e.access_count as i64,
            speaker: e.speaker.clone().unwrap_or_default(),
            occurred_at: e.occurred_at.unwrap_or(e.created_at),
        }
    }
}

impl From<&crate::memory::MemoryEntry> for MemoryHit {
    fn from(entry: &crate::memory::MemoryEntry) -> Self {
        Self {
            id: entry.id.clone(),
            agent_id: entry.agent_id.clone(),
            kind: entry.kind.as_str().to_string(),
            content: entry.content.clone(),
            tags: rune_tags(&entry.tags),
            importance: entry.importance,
            score: 0.0,
            created_at: entry.created_at,
            access_count: entry.access_count as i64,
            speaker: entry.speaker.clone().unwrap_or_default(),
            occurred_at: entry.occurred_at.unwrap_or(entry.created_at),
        }
    }
}

fn to_vm(msg: &str) -> VmError {
    VmError::panic(msg.to_string())
}

fn fail<T>(msg: &str) -> VmResult<T> {
    VmResult::Err(to_vm(msg))
}

fn to_rune_vec<I: IntoIterator<Item = MemoryHit>>(iter: I) -> VmResult<RuneVec<MemoryHit>> {
    let mut out = RuneVec::new();
    for hit in iter {
        if let Err(e) = out.try_push(hit) {
            return fail(&e.to_string());
        }
    }
    VmResult::Ok(out)
}

macro_rules! lock_or {
    ($store:expr) => {
        match $store.lock() {
            Ok(guard) => guard,
            Err(e) => return fail(&format!("memory store lock poisoned: {e}")),
        }
    };
}

pub fn memory_module(store: Arc<Mutex<MemoryStore>>) -> std::result::Result<Module, ContextError> {
    let mut module = Module::new();
    module.ty::<MemoryHit>()?;

    let s = store.clone();
    module
        .function(
            "mem_remember",
            move |content: String,
                  kind: String,
                  tags: RuneVec<String>,
                  importance: f64|
                  -> VmResult<String> {
                let kind = match MemoryKind::parse(&kind) {
                    Ok(kind) => kind,
                    Err(e) => return fail(&e.to_string()),
                };
                let tags: Vec<String> = tags.into_iter().collect();
                let mut guard = lock_or!(&s);
                match guard.remember(&content, kind, tags, importance, None) {
                    Ok(entry) => VmResult::Ok(entry.id),
                    Err(e) => fail(&e.to_string()),
                }
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_remember_ttl",
            move |content: String,
                  kind: String,
                  tags: RuneVec<String>,
                  importance: f64,
                  ttl_seconds: i64|
                  -> VmResult<String> {
                let kind = match MemoryKind::parse(&kind) {
                    Ok(kind) => kind,
                    Err(e) => return fail(&e.to_string()),
                };
                let tags: Vec<String> = tags.into_iter().collect();
                let ttl = (ttl_seconds > 0).then_some(ttl_seconds as u64);
                let mut guard = lock_or!(&s);
                match guard.remember(&content, kind, tags, importance, ttl) {
                    Ok(entry) => VmResult::Ok(entry.id),
                    Err(e) => fail(&e.to_string()),
                }
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_ingest",
            move |speaker: String,
                  content: String,
                  occurred_at: i64,
                  tags: RuneVec<String>|
                  -> VmResult<String> {
                let tags: Vec<String> = tags.into_iter().collect();
                let mut guard = lock_or!(&s);
                let turn = crate::memory::Turn {
                    speaker,
                    content,
                    occurred_at: (occurred_at > 0).then_some(occurred_at),
                    tags,
                };
                let config = crate::memory::IngestConfig::default();
                match guard.ingest_turns_with(std::slice::from_ref(&turn), &config) {
                    Ok(stored) => match stored.first() {
                        Some(entry) => VmResult::Ok(entry.id.clone()),
                        None => fail("ingest produced no entry (empty content?)"),
                    },
                    Err(e) => fail(&e.to_string()),
                }
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function("mem_stats", move || -> VmResult<RuneVec<(String, i64)>> {
            let guard = lock_or!(&s);
            let mut out = RuneVec::new();
            for (kind, n) in guard.count_by_kind() {
                let _ = out.try_push((kind.as_str().to_string(), n as i64));
            }
            VmResult::Ok(out)
        })
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_recall",
            move |query: String, limit: i64| -> VmResult<RuneVec<MemoryHit>> {
                let mut guard = lock_or!(&s);
                let hits = guard.recall(&query, None, limit.max(1) as usize);
                to_rune_vec(hits.iter().map(MemoryHit::from))
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_recall_kind",
            move |query: String, kind: String, limit: i64| -> VmResult<RuneVec<MemoryHit>> {
                let kind = match MemoryKind::parse(&kind) {
                    Ok(kind) => kind,
                    Err(e) => return fail(&e.to_string()),
                };
                let mut guard = lock_or!(&s);
                let hits = guard.recall(&query, Some(kind), limit.max(1) as usize);
                to_rune_vec(hits.iter().map(MemoryHit::from))
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_recall_multi_hop",
            move |query: String, limit: i64| -> VmResult<RuneVec<MemoryHit>> {
                let mut guard = lock_or!(&s);
                let cfg = crate::memory::RetrievalConfig::from_env();
                let hits = guard.recall_multi_hop(&query, None, limit.max(1) as usize, &cfg);
                to_rune_vec(hits.iter().map(MemoryHit::from))
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_list",
            move |limit: i64| -> VmResult<RuneVec<MemoryHit>> {
                let guard = lock_or!(&s);
                to_rune_vec(
                    guard
                        .list(None, limit.max(1) as usize)
                        .iter()
                        .map(MemoryHit::from),
                )
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function("mem_forget", move |id: String| -> VmResult<bool> {
            let mut guard = lock_or!(&s);
            match guard.forget(&id) {
                Ok(removed) => VmResult::Ok(removed),
                Err(e) => fail(&e.to_string()),
            }
        })
        .build()?;

    let s = store.clone();
    module
        .function(
            "mem_supersede",
            move |old_id: String, new_id: String| -> VmResult<bool> {
                let mut guard = lock_or!(&s);
                match guard.supersede(&old_id, &new_id) {
                    Ok(done) => VmResult::Ok(done),
                    Err(e) => fail(&e.to_string()),
                }
            },
        )
        .build()?;

    let s = store.clone();
    module
        .function("mem_count", move || -> VmResult<i64> {
            let guard = lock_or!(&s);
            VmResult::Ok(guard.len() as i64)
        })
        .build()?;

    Ok(module)
}

/// Compile the script at `source_path` and call its `pub fn main()`.
pub fn run_script(store: Arc<Mutex<MemoryStore>>, source_path: &Path) -> crate::memory::Result<()> {
    let source = fs::read_to_string(source_path)?;
    run_source(store, &source)
}

pub fn run_source(store: Arc<Mutex<MemoryStore>>, source: &str) -> crate::memory::Result<()> {
    let module = memory_module(store)?;
    let mut context = rune_modules::default_context()?;
    context.install(module)?;
    let runtime = Arc::new(context.runtime()?);

    let mut sources = rune::Sources::new();
    let _ = sources.insert(rune::Source::memory(source)?);

    let mut diagnostics = Diagnostics::new();
    let result = rune::prepare(&mut sources)
        .with_context(&context)
        .with_diagnostics(&mut diagnostics)
        .build();

    if !diagnostics.is_empty() {
        let mut writer = StandardStream::stderr(ColorChoice::Always);
        diagnostics.emit(&mut writer, &sources)?;
    }

    let unit = result?;
    let unit = Arc::new(unit);
    let mut vm = rune::Vm::new(runtime, unit);
    let output = vm.call(["main"], ())?;

    if let Ok(text) = rune::from_value::<String>(output) {
        if !text.is_empty() {
            println!("{text}");
        }
    }
    Ok(())
}
