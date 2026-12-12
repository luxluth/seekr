use crate::app;
use crate::indexer::{self, IndexerMsg};

use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::skim::SkimScoreConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{SystemTime, UNIX_EPOCH};

pub enum SearchEvent {
    Term(String),
    Represent,
    Launched(String),
    RequestClose,
}

pub enum ManagerEvent {
    DisplayEntries(Vec<app::AppEntry>),
    LocalsearchData(Vec<indexer::FileData>),
    Mathematic(f64),
    Clear,
    Close,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FrecencyEntry {
    count: u64,
    last_used: u64,
}

fn frecency_path() -> PathBuf {
    let mut path = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push("seekr");
    path.push("frecency.json");
    path
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_frecency() -> HashMap<String, FrecencyEntry> {
    let path = frecency_path();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_frecency(map: &HashMap<String, FrecencyEntry>) {
    let path = frecency_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(map) {
        let _ = std::fs::write(path, json);
    }
}

fn frecency_bonus(entry: Option<&FrecencyEntry>, now: u64) -> i64 {
    let Some(f) = entry else {
        return 0;
    };
    let age_days = now.saturating_sub(f.last_used) as f64 / 86_400.0;
    let recency = 1.0 / (1.0 + age_days * 0.1);
    ((f.count as f64).ln_1p() * 500.0 * recency) as i64
}

pub struct SearchManager {
    rx: Receiver<SearchEvent>,
    outsender: async_channel::Sender<ManagerEvent>,
    matcher: SkimMatcherV2,
    entries: Vec<app::AppEntry>,
    indexer_tx: Sender<IndexerMsg>,
    frecency: HashMap<String, FrecencyEntry>,
}

impl SearchManager {
    pub fn new(
        config: crate::conf::Config,
    ) -> (
        Self,
        (Sender<SearchEvent>, async_channel::Receiver<ManagerEvent>),
    ) {
        let (insender, rx) = mpsc::channel::<SearchEvent>();
        let (outsender, outrx) = async_channel::bounded::<ManagerEvent>(1);
        let mut score_cfg = SkimScoreConfig::default();

        score_cfg.bonus_first_char_multiplier = 1000;
        score_cfg.bonus_consecutive = 100;

        let indexer_tx = indexer::spawn_indexer(config);

        (
            Self {
                rx,
                outsender,
                matcher: SkimMatcherV2::default()
                    .smart_case()
                    .score_config(score_cfg),
                entries: app::collect_apps(),
                indexer_tx,
                frecency: load_frecency(),
            },
            (insender, outrx),
        )
    }

    pub fn manage(mut self) {
        tokio::spawn(async move {
            while let Ok(ev) = self.rx.recv() {
                match ev {
                    SearchEvent::Term(query) => {
                        let _ = self.outsender.send(ManagerEvent::Clear).await;

                        let now = now_secs();
                        let mut entry_results: Vec<(app::AppEntry, i64)> = self
                            .entries
                            .iter()
                            .filter_map(|entry| {
                                let name_score =
                                    self.matcher.fuzzy_match(&entry.name, &query).unwrap_or(0);
                                let desc_score = self
                                    .matcher
                                    .fuzzy_match(&entry.description, &query)
                                    .unwrap_or(0)
                                    / 2;
                                let base_score = name_score.max(desc_score);
                                if base_score > 0 {
                                    let bonus =
                                        frecency_bonus(self.frecency.get(&entry.name), now);
                                    Some((entry.clone(), base_score + bonus))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        entry_results.sort_by(|(_, a), (_, b)| b.cmp(a));
                        let entry_results: Vec<app::AppEntry> =
                            entry_results.into_iter().map(|(elem, _)| elem).collect();

                        if let Ok(res) = exmex::eval_str::<f64>(&query) {
                            let _ = self.outsender.send(ManagerEvent::Mathematic(res)).await;

                            let top_1 = &entry_results[..1.min(entry_results.len())];
                            if !top_1.is_empty() {
                                let _ = self
                                    .outsender
                                    .send(ManagerEvent::DisplayEntries(top_1.to_vec()))
                                    .await;
                            }
                        } else {
                            if !query.starts_with("@") && !query.is_empty() {
                                let localsearch_sx = self.outsender.clone();
                                let indexer_tx = self.indexer_tx.clone();
                                let query_clone = query.clone();

                                tokio::task::spawn_blocking(move || {
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    match indexer_tx.send(IndexerMsg::Search {
                                        query: query_clone,
                                        reply: tx,
                                    }) {
                                        Ok(_) => {
                                            if let Ok(results) = rx.recv() {
                                                let _ = localsearch_sx.send_blocking(
                                                    ManagerEvent::LocalsearchData(results),
                                                );
                                            }
                                        }
                                        Err(e) => {
                                            tracing::error!(
                                                "Failed to send search query to indexer: {}",
                                                e
                                            );
                                        }
                                    }
                                });
                            }

                            let top_5 = &entry_results[..10.min(entry_results.len())];
                            if !top_5.is_empty() {
                                let _ = self
                                    .outsender
                                    .send(ManagerEvent::DisplayEntries(top_5.to_vec()))
                                    .await;
                            }
                        }
                    }
                    SearchEvent::Represent => self.entries = app::collect_apps(),
                    SearchEvent::Launched(name) => {
                        let now = now_secs();
                        let item = self.frecency.entry(name).or_insert(FrecencyEntry {
                            count: 0,
                            last_used: now,
                        });
                        item.count = item.count.saturating_add(1);
                        item.last_used = now;
                        save_frecency(&self.frecency);
                    }
                    SearchEvent::RequestClose => {
                        let _ = self.outsender.send(ManagerEvent::Close).await;
                        let _ = self.indexer_tx.send(IndexerMsg::Tick);
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_frecency_bonus_increases_with_count_and_recency() {
        let now = 1_700_000_000;
        assert_eq!(frecency_bonus(None, now), 0);

        let recent_many = FrecencyEntry {
            count: 10,
            last_used: now,
        };
        let recent_one = FrecencyEntry {
            count: 1,
            last_used: now,
        };
        let old_one = FrecencyEntry {
            count: 1,
            last_used: now - 30 * 86_400,
        };

        assert!(frecency_bonus(Some(&recent_many), now) > frecency_bonus(Some(&recent_one), now));
        assert!(frecency_bonus(Some(&recent_one), now) > frecency_bonus(Some(&old_one), now));
    }
}
