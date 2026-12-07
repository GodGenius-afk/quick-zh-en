pub mod cedict;
pub mod freq;
pub mod online;

#[allow(unused_imports)]
pub use cedict::{detect_direction, Candidate, CedictDict, TranslationDirection};
#[allow(unused_imports)]
pub use freq::{freq_label, EnFreqTable};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const ONLINE_DEBOUNCE_MS: u64 = 250;

pub type OnlineCallback = Box<dyn Fn(u64, Vec<Candidate>, Option<String>) + Send + Sync>;
pub type DictLoadedCallback = Box<dyn Fn() + Send + Sync>;
type TranslateFn = Box<dyn Fn(&str) -> Result<Vec<Candidate>, String> + Send + Sync>;

/// Hybrid offline CC-CEDICT + debounced online translator orchestrator.
pub struct Translator {
    dict: Arc<OnceLock<Arc<CedictDict>>>,
    freq: Arc<OnceLock<Arc<EnFreqTable>>>,
    sort_by_freq: Arc<AtomicBool>,
    pending: Arc<(Mutex<Option<(u64, String)>>, Condvar)>,
    shutdown: Arc<AtomicBool>,
}

impl Translator {
    /// Spawns background dictionary loading and a single debounced online translation worker.
    pub fn new(on_online: OnlineCallback, on_dict_loaded: Option<DictLoadedCallback>) -> Self {
        Self::with_translator(
            on_online,
            on_dict_loaded,
            Box::new(online::translate),
            Duration::from_millis(ONLINE_DEBOUNCE_MS),
        )
    }

    fn with_translator(
        on_online: OnlineCallback,
        on_dict_loaded: Option<DictLoadedCallback>,
        translate_fn: TranslateFn,
        debounce: Duration,
    ) -> Self {
        let dict = Arc::new(OnceLock::new());
        let dict_bg = Arc::clone(&dict);
        let freq = Arc::new(OnceLock::new());
        let freq_bg = Arc::clone(&freq);
        let sort_by_freq = Arc::new(AtomicBool::new(true));

        thread::Builder::new()
            .name("cedict-loader".to_string())
            .spawn(move || {
                if let Ok(loaded_freq) = EnFreqTable::load() {
                    let _ = freq_bg.set(Arc::new(loaded_freq));
                }
                if let Ok(loaded) = CedictDict::load() {
                    let _ = dict_bg.set(Arc::new(loaded));
                    if let Some(cb) = on_dict_loaded {
                        cb();
                    }
                }
            })
            .ok();

        let pending = Arc::new((Mutex::new(None), Condvar::new()));
        let pending_bg = Arc::clone(&pending);
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let freq_worker = Arc::clone(&freq);
        let sort_by_freq_worker = Arc::clone(&sort_by_freq);

        thread::Builder::new()
            .name("online-translator".to_string())
            .spawn(move || {
                run_worker_loop(
                    pending_bg,
                    shutdown_bg,
                    freq_worker,
                    sort_by_freq_worker,
                    on_online,
                    translate_fn,
                    debounce,
                );
            })
            .ok();

        Self {
            dict,
            freq,
            sort_by_freq,
            pending,
            shutdown,
        }
    }

    /// Returns true once the background CC-CEDICT dictionary has finished loading.
    #[allow(dead_code)]
    pub fn is_dict_loaded(&self) -> bool {
        self.dict.get().is_some()
    }

    /// Updates whether Zh->En online & offline results are ranked by English corpus frequency.
    pub fn set_sort_by_frequency(&self, enabled: bool) {
        self.sort_by_freq.store(enabled, Ordering::Release);
    }

    /// Performs an immediate in-memory CC-CEDICT lookup, or returns empty if still loading.
    pub fn search_offline(&self, query: &str, sort_by_freq: bool) -> Vec<Candidate> {
        match self.dict.get() {
            Some(dict) => dict.search_with_freq(
                query,
                self.freq.get().map(|a| a.as_ref()),
                sort_by_freq,
            ),
            None => Vec::new(),
        }
    }

    /// Queues an online translation request subject to 250ms debounce.
    /// Any newer request supersedes older pending requests.
    pub fn request_online(&self, request_id: u64, query: String) {
        let (lock, cvar) = &*self.pending;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some((request_id, query));
            cvar.notify_one();
        }
    }
}

impl Drop for Translator {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let (lock, cvar) = &*self.pending;
        if let Ok(mut guard) = lock.lock() {
            *guard = None;
            cvar.notify_all();
        }
    }
}

fn run_worker_loop(
    pending: Arc<(Mutex<Option<(u64, String)>>, Condvar)>,
    shutdown: Arc<AtomicBool>,
    freq: Arc<OnceLock<Arc<EnFreqTable>>>,
    sort_by_freq: Arc<AtomicBool>,
    on_online: OnlineCallback,
    translate_fn: TranslateFn,
    debounce: Duration,
) {
    let (lock, cvar) = &*pending;

    loop {
        let mut current = {
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            while guard.is_none() && !shutdown.load(Ordering::Acquire) {
                let Ok(next_guard) = cvar.wait(guard) else {
                    return;
                };
                guard = next_guard;
            }
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            match guard.take() {
                Some(item) => item,
                None => continue,
            }
        };

        // Debounce window: reset deadline whenever a newer query arrives.
        let mut deadline = Instant::now() + debounce;
        loop {
            let now = Instant::now();
            if now >= deadline {
                // Drain one last time in case a newer request raced right at the deadline.
                if let Ok(mut guard) = lock.lock() {
                    if let Some(newer) = guard.take() {
                        current = newer;
                        deadline = Instant::now() + debounce;
                        continue;
                    }
                }
                break;
            }

            let remaining = deadline.saturating_duration_since(now);
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            if let Some(newer) = guard.take() {
                current = newer;
                deadline = Instant::now() + debounce;
                continue;
            }
            let Ok((after_guard, _)) = cvar.wait_timeout(guard, remaining) else {
                return;
            };
            let mut after_guard = after_guard;
            if shutdown.load(Ordering::Acquire) {
                return;
            }
            if let Some(newer) = after_guard.take() {
                current = newer;
                deadline = Instant::now() + debounce;
            }
        }

        let (request_id, query) = current;
        let trimmed = query.trim();
        if trimmed.is_empty() {
            continue;
        }

        let outcome = translate_fn(trimmed);

        // Skip emitting stale results if a newer query has already been queued.
        let superseded = lock
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
            || shutdown.load(Ordering::Acquire);
        if superseded {
            continue;
        }

        match outcome {
            Ok(mut candidates) => {
                if detect_direction(trimmed) == TranslationDirection::ZhToEn {
                    if let Some(freq_table) = freq.get() {
                        annotate_and_sort_online_candidates(
                            &mut candidates,
                            freq_table,
                            sort_by_freq.load(Ordering::Acquire),
                        );
                    }
                }
                on_online(request_id, candidates, None);
            }
            Err(err) => on_online(request_id, Vec::new(), Some(err)),
        }
    }
}

fn annotate_and_sort_online_candidates(
    candidates: &mut [Candidate],
    freq_table: &EnFreqTable,
    sort_by_freq: bool,
) {
    for c in candidates.iter_mut() {
        let score = freq_table.phrase_zipf_x10(&c.text);
        c.freq_score = Some(score);
        c.freq_label = freq_label(score);
    }

    if !sort_by_freq || candidates.len() <= 1 {
        return;
    }

    let keep_primary_first = candidates.first().is_some_and(|c| {
        c.pos.as_deref() == Some("線上翻譯") && c.text.split_whitespace().count() >= 3
    });

    let start_idx = if keep_primary_first { 1 } else { 0 };
    candidates[start_idx..].sort_by(|a, b| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn background_dict_load_fires_callback_and_serves_offline_queries() {
        let (done_tx, done_rx) = mpsc::channel();
        let translator = Translator::with_translator(
            Box::new(|_, _, _| {}),
            Some(Box::new(move || {
                let _ = done_tx.send(());
            })),
            Box::new(|_| Ok(Vec::new())),
            Duration::from_millis(20),
        );

        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("dictionary should load in background");
        assert!(translator.is_dict_loaded());

        for (query, expected_top) in [
            ("電腦", "computer"),
            ("重要", "important"),
            ("忘記", "forget"),
            ("效率", "efficiency"),
            ("開始", "start"),
        ] {
            let results = translator.search_offline(query, true);
            assert!(!results.is_empty(), "expected results for {query}");
            assert!(
                results.iter().all(|c| c.freq_score.is_some()),
                "expected freq_score on Zh->En offline results for {query}"
            );
            assert!(
                results
                    .iter()
                    .take(3)
                    .any(|c| c.text.to_ascii_lowercase().contains(expected_top)),
                "expected '{expected_top}' in top 3 for {query}: {results:?}"
            );

            let unsorted = translator.search_offline(query, false);
            let raw = translator.dict.get().unwrap().search(query);
            assert_eq!(
                unsorted.iter().map(|c| &c.text).collect::<Vec<_>>(),
                raw.iter().map(|c| &c.text).collect::<Vec<_>>()
            );
        }

        let rev = translator.search_offline("computer", true);
        assert!(!rev.is_empty());
        assert!(rev.iter().any(|c| c.text == "電腦"));
        assert!(rev.iter().all(|c| c.freq_score.is_none() && c.freq_label.is_none()));
    }

    #[test]
    fn debounce_drains_superseded_queries_and_runs_only_latest() {
        let (tx, rx) = mpsc::channel::<(u64, Vec<Candidate>, Option<String>)>();
        let seen_queries = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&seen_queries);

        let translator = Translator::with_translator(
            Box::new(move |id, cands, err| {
                let _ = tx.send((id, cands, err));
            }),
            None,
            Box::new(move |q| {
                seen_clone.lock().unwrap().push(q.to_string());
                Ok(vec![Candidate {
                    text: format!("en:{q}"),
                    source_text: q.to_string(),
                    pos: Some("線上翻譯".to_string()),
                    source: "online",
                    note: None,
                    freq_score: None,
                    freq_label: None,
                    match_tier: 0,
                }])
            }),
            Duration::from_millis(60),
        );

        translator.request_online(1, "電".to_string());
        thread::sleep(Duration::from_millis(15));
        translator.request_online(2, "電腦".to_string());
        thread::sleep(Duration::from_millis(15));
        translator.request_online(3, "電腦桌".to_string());

        let (id, cands, err) = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("latest debounced query should complete");
        assert_eq!(id, 3);
        assert!(err.is_none());
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].text, "en:電腦桌");

        // Ensure no earlier queries were executed
        assert!(rx.recv_timeout(Duration::from_millis(120)).is_err());
        let recorded = seen_queries.lock().unwrap();
        assert_eq!(*recorded, vec!["電腦桌".to_string()]);
    }

    #[test]
    fn online_worker_annotates_and_sorts_zh_to_en_preserving_multiword_primary() {
        let (done_tx, done_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel::<(u64, Vec<Candidate>, Option<String>)>();

        let mk = |text: &str, pos: Option<&str>| Candidate {
            text: text.to_string(),
            source_text: "測試".to_string(),
            pos: pos.map(str::to_string),
            source: "online",
            note: None,
            freq_score: None,
            freq_label: None,
            match_tier: 0,
        };

        let translator = Translator::with_translator(
            Box::new(move |id, cands, err| {
                let _ = tx.send((id, cands, err));
            }),
            Some(Box::new(move || {
                let _ = done_tx.send(());
            })),
            Box::new(move |q| {
                if q == "忘記" {
                    Ok(vec![
                        mk("oblivious", Some("線上翻譯")),
                        mk("neglect", Some("動詞")),
                        mk("forget", Some("動詞")),
                    ])
                } else {
                    Ok(vec![
                        mk("this is a long sentence", Some("線上翻譯")),
                        mk("oblivious", Some("形容詞")),
                        mk("forget", Some("動詞")),
                    ])
                }
            }),
            Duration::from_millis(15),
        );

        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("freq table should load before callback");

        // Single-word primary should be sorted along with synonyms
        translator.request_online(1, "忘記".to_string());
        let (id, cands, _) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(id, 1);
        assert_eq!(cands[0].text, "forget");
        assert!(cands[0].freq_score.unwrap() > cands.last().unwrap().freq_score.unwrap());
        assert!(cands.iter().all(|c| c.freq_score.is_some()));

        // >=3-word primary translation stays at index 0 while remaining candidates sort by frequency
        translator.request_online(2, "這是一個長句子".to_string());
        let (id, cands, _) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(id, 2);
        assert_eq!(cands[0].text, "this is a long sentence");
        assert_eq!(cands[1].text, "forget");
        assert_eq!(cands[2].text, "oblivious");

        // Disabling sort_by_frequency keeps original order while still annotating scores
        translator.set_sort_by_frequency(false);
        translator.request_online(3, "忘記".to_string());
        let (id, cands, _) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(id, 3);
        assert_eq!(
            cands.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["oblivious", "neglect", "forget"]
        );
        assert!(cands.iter().all(|c| c.freq_score.is_some()));
    }
}
