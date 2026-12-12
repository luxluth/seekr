use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use crate::conf::Config;
use ignore::WalkBuilder;
use notify_debouncer_mini::{
    DebounceEventResult, DebouncedEventBatch, new_debouncer, notify::RecursiveMode,
};
use tantivy::collector::TopDocs;
use tantivy::query::{BooleanQuery, Occur, Query, TermQuery};
use tantivy::schema::*;
use tantivy::tokenizer::{LowerCaser, NgramTokenizer, TextAnalyzer, TokenStream};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};
use tracing::{debug, error, info, warn};

const MEMORY_BUDGET: usize = 15_000_000; // 15MB
const COMMIT_INTERVAL: Duration = Duration::from_secs(5);
const FILENAME_TOKENIZER: &str = "filename_ngram";

bitflags::bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct FileFlags: u64 {
        const DIRECTORY = 1 << 0;
        const GIT_REPO = 1 << 1;
        const JAVASCRIPT_PROJECT = 1 << 2;
        const RUST_PROJECT = 1 << 3;
        const PYTHON_PROJECT = 1 << 4;
        const GO_PROJECT = 1 << 5;
    }
}

impl FileFlags {
    pub fn detect(path: &Path) -> Self {
        if !path.is_dir() {
            return Self::empty();
        }
        let mut flags = Self::DIRECTORY;
        if path.join(".git").exists() {
            flags |= Self::GIT_REPO;
        }
        if path.join("package.json").exists() {
            flags |= Self::JAVASCRIPT_PROJECT;
        }
        if path.join("Cargo.toml").exists() {
            flags |= Self::RUST_PROJECT;
        }
        if path.join("pyproject.toml").exists() || path.join("requirements.txt").exists() {
            flags |= Self::PYTHON_PROJECT;
        }
        if path.join("go.mod").exists() {
            flags |= Self::GO_PROJECT;
        }
        flags
    }

    pub fn labels(self) -> Vec<&'static str> {
        let mut tags = Vec::new();
        if self.contains(Self::GIT_REPO) {
            tags.push("git");
        }
        if self.contains(Self::JAVASCRIPT_PROJECT) {
            tags.push("js");
        }
        if self.contains(Self::RUST_PROJECT) {
            tags.push("rust");
        }
        if self.contains(Self::PYTHON_PROJECT) {
            tags.push("python");
        }
        if self.contains(Self::GO_PROJECT) {
            tags.push("go");
        }
        tags
    }
}

#[derive(Debug, Clone)]
pub struct FileData {
    pub mime: Option<String>,
    pub path: Option<PathBuf>,
    pub uri: String,
    pub score: f32,
    pub flags: FileFlags,
}

impl PartialEq for FileData {
    fn eq(&self, other: &Self) -> bool {
        self.score == other.score
    }
}

impl Eq for FileData {}

impl PartialOrd for FileData {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.score.partial_cmp(&other.score)
    }
}

impl Ord for FileData {
    fn cmp(&self, other: &Self) -> Ordering {
        self.partial_cmp(other).unwrap_or(Ordering::Equal)
    }
}

impl FileData {
    pub fn try_open(&self) -> bool {
        let mut cmd = std::process::Command::new("xdg-open");
        cmd.arg(&self.uri);

        match cmd.spawn() {
            Ok(_) => true,
            Err(_) => false,
        }
    }

    #[inline]
    pub fn icon(&self) -> gtk::gio::Icon {
        let mut icon_name = "text-x-preview";
        if let Some(mime) = &self.mime {
            let attempt = mime.replacen("/", "-", 1);
            icon_name = attempt.as_str();
            crate::icons::get_icon(icon_name)
        } else {
            crate::icons::get_icon(icon_name)
        }
    }
}

pub enum IndexerMsg {
    Search {
        query: String,
        reply: Sender<Vec<FileData>>,
    },
    FileChanged(PathBuf),
    PruneDeleted,
    Tick,
}

struct InnerIndexer {
    index: Index,
    writer: IndexWriter,
    reader: IndexReader,
    filename_field: Field,
    path_field: Field,
    mtime_field: Field,
    flags_field: Field,
    indexed_mtimes: HashMap<String, u64>,
    config: Config,
}

fn file_mtime_secs(path: &Path) -> Option<u64> {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn build_schema() -> (Schema, Field, Field, Field, Field) {
    let mut schema_builder = Schema::builder();
    let filename_indexing = TextFieldIndexing::default()
        .set_tokenizer(FILENAME_TOKENIZER)
        .set_index_option(IndexRecordOption::WithFreqs);
    let filename_options = TextOptions::default()
        .set_indexing_options(filename_indexing)
        .set_stored();

    let filename_field = schema_builder.add_text_field("filename", filename_options);
    let path_field = schema_builder.add_text_field("path", STRING | STORED);
    let mtime_field = schema_builder.add_u64_field("mtime", STORED);
    let flags_field = schema_builder.add_u64_field("flags", STORED);

    (
        schema_builder.build(),
        filename_field,
        path_field,
        mtime_field,
        flags_field,
    )
}

impl InnerIndexer {
    fn new(index_dir: &Path, config: Config) -> tantivy::Result<Self> {
        let (schema, filename_field, path_field, mtime_field, flags_field) = build_schema();

        let index = if index_dir.exists() {
            match Index::open_in_dir(index_dir) {
                Ok(existing) if existing.schema() == schema => existing,
                _ => {
                    let _ = fs::remove_dir_all(index_dir);
                    fs::create_dir_all(index_dir)?;
                    Index::create_in_dir(index_dir, schema.clone())?
                }
            }
        } else {
            fs::create_dir_all(index_dir)?;
            Index::create_in_dir(index_dir, schema.clone())?
        };

        let ngram_analyzer = TextAnalyzer::builder(NgramTokenizer::new(2, 4, false)?)
            .filter(LowerCaser)
            .build();
        index.tokenizers().register(FILENAME_TOKENIZER, ngram_analyzer);

        let writer = index.writer_with_num_threads(1, MEMORY_BUDGET)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;

        let mut indexed_mtimes = HashMap::new();
        let searcher = reader.searcher();
        for segment_reader in searcher.segment_readers() {
            let store_reader = segment_reader.get_store_reader(1)?;
            for doc_id in 0..segment_reader.max_doc() {
                if segment_reader.is_deleted(doc_id) {
                    continue;
                }
                if let Ok(doc) = store_reader.get::<TantivyDocument>(doc_id) {
                    if let (Some(path), Some(mtime)) = (
                        doc.get_first(path_field).and_then(|v| v.as_str()),
                        doc.get_first(mtime_field).and_then(|v| v.as_u64()),
                    ) {
                        indexed_mtimes.insert(path.to_string(), mtime);
                    }
                }
            }
        }

        Ok(Self {
            index,
            writer,
            reader,
            filename_field,
            path_field,
            mtime_field,
            flags_field,
            indexed_mtimes,
            config,
        })
    }

    fn remove_file(&mut self, path: &Path) -> bool {
        let path_str = path.to_string_lossy().to_string();
        if self.indexed_mtimes.remove(&path_str).is_some() {
            let term = Term::from_field_text(self.path_field, &path_str);
            self.writer.delete_term(term);
            true
        } else {
            false
        }
    }

    fn prune_deleted(&mut self) -> bool {
        let missing: Vec<String> = self
            .indexed_mtimes
            .keys()
            .filter(|p| !Path::new(p).exists())
            .cloned()
            .collect();
        let changed = !missing.is_empty();
        for path_str in missing {
            self.indexed_mtimes.remove(&path_str);
            let term = Term::from_field_text(self.path_field, &path_str);
            self.writer.delete_term(term);
        }
        changed
    }

    fn index_file(&mut self, path: &Path) -> bool {
        if !path.exists() {
            return self.remove_file(path);
        }
        if !should_index(path, &self.config) {
            return false;
        }

        let mtime = file_mtime_secs(path).unwrap_or(0);
        let path_str = path.to_string_lossy().to_string();

        if self.indexed_mtimes.get(&path_str) == Some(&mtime) {
            return false;
        }

        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();

        // Remove existing document for this path to avoid duplicates (update)
        let term = Term::from_field_text(self.path_field, &path_str);
        self.writer.delete_term(term);

        let flags = FileFlags::detect(path);

        let mut doc = TantivyDocument::default();
        doc.add_text(self.filename_field, &filename);
        doc.add_text(self.path_field, &path_str);
        doc.add_u64(self.mtime_field, mtime);
        doc.add_u64(self.flags_field, flags.bits());

        if let Err(e) = self.writer.add_document(doc) {
            error!("Failed to add document: {}", e);
            return false;
        }
        self.indexed_mtimes.insert(path_str, mtime);
        true
    }

    fn commit(&mut self) {
        if let Err(e) = self.writer.commit() {
            error!("Failed to commit index: {}", e);
        } else if let Err(e) = self.reader.reload() {
            error!("Failed to reload index reader: {}", e);
        }
    }

    fn search(&self, query_str: &str) -> Vec<FileData> {
        let trimmed = query_str.trim();
        if trimmed.chars().count() < 2 {
            return vec![];
        }

        let Some(mut analyzer) = self.index.tokenizers().get(FILENAME_TOKENIZER) else {
            return vec![];
        };

        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        let mut token_stream = analyzer.token_stream(trimmed);
        while token_stream.advance() {
            let term = Term::from_field_text(self.filename_field, &token_stream.token().text);
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(term, IndexRecordOption::WithFreqs)),
            ));
        }

        if clauses.is_empty() {
            return vec![];
        }

        let searcher = self.reader.searcher();
        let query = BooleanQuery::new(clauses);

        let top_docs = match searcher.search(&query, &TopDocs::with_limit(20).order_by_score()) {
            Ok(d) => d,
            Err(e) => {
                error!("Search error: {}", e);
                return vec![];
            }
        };

        let mut results = Vec::new();
        for (score, doc_address) in top_docs {
            if let Ok(retrieved_doc) = searcher.doc::<TantivyDocument>(doc_address) {
                let path_str = retrieved_doc
                    .get_first(self.path_field)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let flags = FileFlags::from_bits_truncate(
                    retrieved_doc
                        .get_first(self.flags_field)
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0),
                );

                let path = PathBuf::from(&path_str);
                let mime = if flags.contains(FileFlags::DIRECTORY) || path.is_dir() {
                    Some("inode/directory".to_string())
                } else {
                    mime_guess::from_path(&path).first().map(|m| m.to_string())
                };
                let uri = format!("file://{}", path_str);

                results.push(FileData {
                    mime,
                    path: Some(path),
                    uri,
                    score,
                    flags,
                });
            }
        }
        // Explicitly sort just in case, though TopDocs guarantees it.
        // Reverse because we want highest score first.
        results.sort_by(|a, b| b.partial_cmp(a).unwrap_or(Ordering::Equal));
        results
    }
}

fn should_index(path: &Path, config: &Config) -> bool {
    // Ignore hidden files and directories
    if path
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
    {
        return false;
    }
    // Ignore specific directories
    if path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        // Default exclusions
        if s == "node_modules" || s == "target" || s == "venv" || s == "dist" || s == "build" {
            return true;
        }

        config
            .file_indexer
            .exclude_directories
            .iter()
            .any(|ex| s == *ex)
    }) {
        return false;
    }
    true
}

fn get_index_roots(config: &Config) -> Vec<PathBuf> {
    if !config.file_indexer.include_directories.is_empty() {
        config
            .file_indexer
            .include_directories
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .collect()
    } else {
        vec![
            dirs::document_dir(),
            dirs::download_dir(),
            dirs::picture_dir(),
            dirs::video_dir(),
            dirs::audio_dir(),
            dirs::desktop_dir(),
        ]
        .into_iter()
        .flatten()
        .filter(|p| p.exists())
        .collect()
    }
}

fn perform_cold_scan(tx: Sender<IndexerMsg>, config: Config) {
    let roots = get_index_roots(&config);

    info!("Starting cold scan on {:?}", roots);

    for root in roots {
        let config_filter = config.clone();
        let walker = WalkBuilder::new(&root)
            .hidden(true)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .follow_links(false)
            .filter_entry(move |entry| should_index(entry.path(), &config_filter))
            .build();

        for entry in walker {
            match entry {
                Ok(dir_entry) => {
                    let path = dir_entry.path();
                    if dir_entry
                        .file_type()
                        .is_some_and(|ft| ft.is_file() || ft.is_dir())
                    {
                        let _ = tx.send(IndexerMsg::FileChanged(path.to_path_buf()));
                    }
                }
                Err(e) => debug!("Walk error: {}", e),
            }
        }
    }
    info!("Cold scan complete");
}

fn get_index_dir() -> PathBuf {
    let mut path = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("seekr");
    path.push("index");
    path
}

pub fn spawn_indexer(config: Config) -> Sender<IndexerMsg> {
    let (tx, rx) = mpsc::channel();
    let tx_clone = tx.clone();
    let config_clone = config.clone();

    thread::spawn(move || {
        info!("Indexer started");
        let index_dir = get_index_dir();
        let mut indexer = match InnerIndexer::new(&index_dir, config.clone()) {
            Ok(i) => i,
            Err(e) => {
                error!("Failed to create indexer at {:?}: {}", index_dir, e);
                return;
            }
        };

        // Start Watcher
        let tx_watcher = tx_clone.clone();
        let mut debouncer = new_debouncer(
            Duration::from_secs(2),
            move |res: DebounceEventResult| match res {
                Ok(DebouncedEventBatch::Events(events)) => {
                    for event in events {
                        let _ = tx_watcher.send(IndexerMsg::FileChanged(event.path));
                    }
                }
                Ok(_) => {
                    warn!("File watcher missed events; some changes may not be indexed");
                }
                Err(e) => error!("Watch error: {:?}", e),
            },
        )
        .expect("Failed to create watcher");

        // Watch Documents, Downloads, Pictures, etc., OR custom included dirs
        for dir in get_index_roots(&config) {
            let _ = debouncer.watcher().watch(&dir, RecursiveMode::Recursive);
        }

        // Start Cold Scan
        let tx_crawler = tx_clone.clone();
        thread::spawn(move || {
            perform_cold_scan(tx_crawler.clone(), config_clone);
            let _ = tx_crawler.send(IndexerMsg::PruneDeleted);
            // Trigger a commit after scan
            let _ = tx_crawler.send(IndexerMsg::Tick);
        });

        // Ticker
        let tx_tick = tx_clone.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(COMMIT_INTERVAL);
                if tx_tick.send(IndexerMsg::Tick).is_err() {
                    break;
                }
            }
        });

        let mut dirty = false;

        while let Ok(msg) = rx.recv() {
            match msg {
                IndexerMsg::Search { query, reply } => {
                    if dirty {
                        indexer.commit();
                        dirty = false;
                    }
                    let results = indexer.search(&query);
                    let _ = reply.send(results);
                }
                IndexerMsg::FileChanged(path) => {
                    if indexer.index_file(&path) {
                        dirty = true;
                    }
                }
                IndexerMsg::PruneDeleted => {
                    if indexer.prune_deleted() {
                        dirty = true;
                    }
                }
                IndexerMsg::Tick => {
                    if dirty {
                        indexer.commit();
                        dirty = false;
                    }
                }
            }
        }
    });

    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ngram_search_matches_short_and_substring_names() {
        let dir = std::env::temp_dir().join("seekr_test_indexer_mtk");
        let _ = fs::remove_dir_all(&dir);
        let config = Config::default();
        let mut indexer = InnerIndexer::new(&dir, config).unwrap();

        let mut doc = TantivyDocument::default();
        doc.add_text(indexer.filename_field, "mtk");
        doc.add_text(indexer.path_field, "/home/luxluth/Code/probe/mtk");
        doc.add_u64(indexer.mtime_field, 1);
        doc.add_u64(indexer.flags_field, FileFlags::DIRECTORY.bits());
        indexer.writer.add_document(doc).unwrap();
        indexer.commit();

        let results = indexer.search("mtk");
        assert!(!results.is_empty(), "expected 'mtk' to match 'mtk'");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_should_index_filters_hidden_and_excluded() {
        let mut config = Config::default();
        config.file_indexer.exclude_directories = vec!["custom_skip".to_string()];

        assert!(!should_index(Path::new("/home/user/.git/config"), &config));
        assert!(!should_index(Path::new("/home/user/proj/node_modules/pkg"), &config));
        assert!(!should_index(Path::new("/home/user/proj/target/debug"), &config));
        assert!(!should_index(Path::new("/home/user/custom_skip/file.txt"), &config));
        assert!(should_index(Path::new("/home/user/Code/seekr/src/main.rs"), &config));
    }

    #[test]
    fn test_file_flags_detect_and_labels() {
        let dir = std::env::temp_dir().join("seekr_test_flags_project");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]").unwrap();

        let flags = FileFlags::detect(&dir);
        assert!(flags.contains(FileFlags::DIRECTORY));
        assert!(flags.contains(FileFlags::GIT_REPO));
        assert!(flags.contains(FileFlags::RUST_PROJECT));
        assert!(!flags.contains(FileFlags::JAVASCRIPT_PROJECT));
        assert_eq!(flags.labels(), vec!["git", "rust"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
