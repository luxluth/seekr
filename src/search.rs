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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitEval {
    pub exact: Option<String>,
    pub value: String,
    pub dimension: Option<String>,
    pub properties: Vec<(String, String)>,
}

pub enum ManagerEvent {
    DisplayEntries {
        entries: Vec<app::AppEntry>,
        is_strong: bool,
    },
    LocalsearchData {
        files: Vec<indexer::FileData>,
        is_strong: bool,
    },
    Mathematic(f64),
    UnitConversion(UnitEval),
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
    rink_ctx: Option<rink_core::Context>,
}

fn looks_like_unit_query(query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return false;
    }
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    let lower = trimmed.to_lowercase();
    let has_conversion_kw =
        lower.contains(" to ") || lower.contains(" in ") || lower.contains(" -> ");
    has_digit || has_conversion_kw
}

enum EvalOutput {
    Math(f64),
    Unit(UnitEval),
}

fn strip_trailing_paren(s: &str) -> (&str, Option<String>) {
    let trimmed = s.trim();
    if let Some(open) = trimmed.rfind(" (") {
        if trimmed.ends_with(')') {
            let dim = trimmed[open + 2..trimmed.len() - 1].trim();
            return (&trimmed[..open], (!dim.is_empty()).then(|| dim.to_string()));
        }
    }
    (trimmed, None)
}

fn humanize_prop_key(key: &str) -> String {
    let spaced = key.trim().replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn parse_rink_output(raw: &str) -> Option<UnitEval> {
    let trimmed = raw.trim();

    if let Some((subject, rest)) = trimmed.split_once(':') {
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        if rest.contains("; ") || rest.contains(" = ") {
            let properties: Vec<(String, String)> = rest
                .split("; ")
                .filter_map(|part| {
                    let clean = strip_trailing_paren(part).0;
                    clean
                        .split_once(" = ")
                        .map(|(k, v)| (humanize_prop_key(k), v.trim().to_string()))
                })
                .collect();
            if !properties.is_empty() {
                return Some(UnitEval {
                    exact: Some(subject.trim().to_string()),
                    value: String::new(),
                    dimension: None,
                    properties,
                });
            }
        }
    }

    let (body, dimension) = strip_trailing_paren(trimmed);

    if let Some((exact, value)) = body.split_once(", ") {
        Some(UnitEval {
            exact: Some(exact.trim().to_string()),
            value: value.trim().to_string(),
            dimension,
            properties: Vec::new(),
        })
    } else {
        Some(UnitEval {
            exact: None,
            value: body.trim().to_string(),
            dimension,
            properties: Vec::new(),
        })
    }
}

fn evaluate_math_or_unit(
    rink_ctx: Option<&mut rink_core::Context>,
    query: &str,
) -> Option<EvalOutput> {
    if let Ok(res) = exmex::eval_str::<f64>(query) {
        if res.is_finite() {
            return Some(EvalOutput::Math(res));
        }
    }
    if looks_like_unit_query(query) {
        if let Some(ctx) = rink_ctx {
            if let Ok(out) = rink_core::one_line(ctx, query) {
                if !out.starts_with("Definition:") && !out.is_empty() {
                    return parse_rink_output(&out).map(EvalOutput::Unit);
                }
            }
        }
    }
    None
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
                rink_ctx: rink_core::simple_context().ok(),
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
                        if query.is_empty() || query.starts_with('/') || query.starts_with('@') {
                            continue;
                        }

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

                        let query_lower = query.trim().to_lowercase();
                        let apps_is_strong = !query_lower.is_empty()
                            && entry_results
                                .first()
                                .is_some_and(|e| e.name.to_lowercase().starts_with(&query_lower));

                        if let Some(eval_out) =
                            evaluate_math_or_unit(self.rink_ctx.as_mut(), &query)
                        {
                            let ev = match eval_out {
                                EvalOutput::Math(res) => ManagerEvent::Mathematic(res),
                                EvalOutput::Unit(unit) => ManagerEvent::UnitConversion(unit),
                            };
                            let _ = self.outsender.send(ev).await;

                            let top_1 = &entry_results[..1.min(entry_results.len())];
                            if !top_1.is_empty() {
                                let _ = self
                                    .outsender
                                    .send(ManagerEvent::DisplayEntries {
                                        entries: top_1.to_vec(),
                                        is_strong: apps_is_strong,
                                    })
                                    .await;
                            }
                        } else {
                            if !query.starts_with("@") && !query.starts_with("/") && !query.is_empty()
                            {
                                let localsearch_sx = self.outsender.clone();
                                let indexer_tx = self.indexer_tx.clone();
                                let query_clone = query.clone();
                                let query_lower_clone = query_lower.clone();

                                tokio::task::spawn_blocking(move || {
                                    let (tx, rx) = std::sync::mpsc::channel();
                                    match indexer_tx.send(IndexerMsg::Search {
                                        query: query_clone,
                                        reply: tx,
                                    }) {
                                        Ok(_) => {
                                            if let Ok(results) = rx.recv() {
                                                let files_is_strong = results
                                                    .first()
                                                    .and_then(|f| {
                                                        f.path
                                                            .as_ref()?
                                                            .file_name()?
                                                            .to_str()
                                                    })
                                                    .is_some_and(|name| {
                                                        name.to_lowercase()
                                                            .starts_with(&query_lower_clone)
                                                    });
                                                let _ = localsearch_sx.send_blocking(
                                                    ManagerEvent::LocalsearchData {
                                                        files: results,
                                                        is_strong: files_is_strong,
                                                    },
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
                                    .send(ManagerEvent::DisplayEntries {
                                        entries: top_5.to_vec(),
                                        is_strong: apps_is_strong,
                                    })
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

    #[test]
    fn test_evaluate_math_and_rink_units() {
        let mut ctx = rink_core::simple_context().unwrap();
        match evaluate_math_or_unit(Some(&mut ctx), "2 + 3 * 4") {
            Some(EvalOutput::Math(v)) => assert_eq!(v, 14.0),
            _ => panic!("expected math result"),
        }
        match evaluate_math_or_unit(Some(&mut ctx), "1 meter to inches") {
            Some(EvalOutput::Unit(u)) => {
                assert_eq!(u.exact.as_deref(), Some("5000/127"));
                assert!(u.value.contains("39.37"));
                assert_eq!(u.dimension.as_deref(), Some("length"));
            }
            _ => panic!("expected unit conversion result"),
        }
        match evaluate_math_or_unit(Some(&mut ctx), "1 Au") {
            Some(EvalOutput::Unit(u)) => {
                assert_eq!(u.exact.as_deref(), Some("gold"));
                assert!(u.properties.iter().any(|(k, v)| k == "Atomic number" && v == "79"));
            }
            _ => panic!("expected substance result for 1 Au"),
        }
        match evaluate_math_or_unit(Some(&mut ctx), "1 Au to e") {
            Some(EvalOutput::Unit(u)) => {
                assert_eq!(u.exact.as_deref(), Some("gold"));
                assert_eq!(u.properties.len(), 1);
                assert_eq!(u.properties[0].0, "Atomic number");
            }
            _ => panic!("expected single-property substance result for 1 Au to e"),
        }
        assert!(evaluate_math_or_unit(Some(&mut ctx), "1 Au to m").is_none());
        assert!(evaluate_math_or_unit(Some(&mut ctx), "firefox").is_none());
    }
}
