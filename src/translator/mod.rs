pub mod cedict;
pub mod enzh;
pub mod freq;
pub mod online;

#[allow(unused_imports)]
pub use cedict::{detect_direction, Candidate, CedictDict, TranslationDirection};
#[allow(unused_imports)]
pub use enzh::EnZhDict;
#[allow(unused_imports)]
pub use freq::{freq_label, EnFreqTable, ZhFreqTable};
#[allow(unused_imports)]
pub use online::OnlineConfig;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

const ONLINE_DEBOUNCE_MS: u64 = 250;
const MAX_OFFLINE_EN_TO_ZH: usize = 24;

pub type OnlineCallback = Box<dyn Fn(u64, Vec<Candidate>, Option<String>) + Send + Sync>;
pub type DictLoadedCallback = Box<dyn Fn() + Send + Sync>;
type TranslateFn = Box<dyn Fn(&str) -> Result<Vec<Candidate>, String> + Send + Sync>;

/// Hybrid offline (CC-CEDICT + lazy multi-source EnZhDict) + debounced online translator orchestrator.
pub struct Translator {
    dict: Arc<OnceLock<Arc<CedictDict>>>,
    enzh: Arc<RwLock<Option<Arc<EnZhDict>>>>,
    freq: Arc<OnceLock<Arc<EnFreqTable>>>,
    zh_freq: Arc<OnceLock<Arc<ZhFreqTable>>>,
    online_cfg: Arc<RwLock<OnlineConfig>>,
    sort_by_freq: Arc<AtomicBool>,
    pending: Arc<(Mutex<Option<(u64, String)>>, Condvar)>,
    shutdown: Arc<AtomicBool>,
}

impl Translator {
    /// Spawns background dictionary loading and a single debounced online translation worker.
    /// `EnZhDict` stays unloaded (`None`) at startup (Strategy A) until the first En->Zh query.
    pub fn new(on_online: OnlineCallback, on_dict_loaded: Option<DictLoadedCallback>) -> Self {
        let dict: Arc<OnceLock<Arc<CedictDict>>> = Arc::new(OnceLock::new());
        let zh_freq: Arc<OnceLock<Arc<ZhFreqTable>>> = Arc::new(OnceLock::new());
        let online_cfg: Arc<RwLock<OnlineConfig>> = Arc::new(RwLock::new(OnlineConfig::default()));
        let dict_for_online = Arc::clone(&dict);
        let zh_freq_for_online = Arc::clone(&zh_freq);
        let online_cfg_for_online = Arc::clone(&online_cfg);
        let translate_fn: TranslateFn = Box::new(move |query: &str| {
            let dict_ref = dict_for_online.get().cloned();
            let zh_freq_ref = zh_freq_for_online.get().cloned();
            let cfg_snapshot = online_cfg_for_online
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            let lookup = move |trad: &str| -> Option<String> {
                dict_ref
                    .as_ref()
                    .and_then(|d| d.to_simplified_fallback(trad))
            };
            online::translate_with_config(
                query,
                &cfg_snapshot,
                Some(&lookup),
                zh_freq_ref.as_deref(),
            )
        });

        Self::with_shared_dict(
            dict,
            zh_freq,
            online_cfg,
            on_online,
            on_dict_loaded,
            translate_fn,
            Duration::from_millis(ONLINE_DEBOUNCE_MS),
        )
    }

    #[cfg(test)]
    fn with_translator(
        on_online: OnlineCallback,
        on_dict_loaded: Option<DictLoadedCallback>,
        translate_fn: TranslateFn,
        debounce: Duration,
    ) -> Self {
        Self::with_shared_dict(
            Arc::new(OnceLock::new()),
            Arc::new(OnceLock::new()),
            Arc::new(RwLock::new(OnlineConfig::default())),
            on_online,
            on_dict_loaded,
            translate_fn,
            debounce,
        )
    }

    fn with_shared_dict(
        dict: Arc<OnceLock<Arc<CedictDict>>>,
        zh_freq: Arc<OnceLock<Arc<ZhFreqTable>>>,
        online_cfg: Arc<RwLock<OnlineConfig>>,
        on_online: OnlineCallback,
        on_dict_loaded: Option<DictLoadedCallback>,
        translate_fn: TranslateFn,
        debounce: Duration,
    ) -> Self {
        let dict_bg = Arc::clone(&dict);
        let freq = Arc::new(OnceLock::new());
        let freq_bg = Arc::clone(&freq);
        let zh_freq_bg = Arc::clone(&zh_freq);
        let enzh: Arc<RwLock<Option<Arc<EnZhDict>>>> = Arc::new(RwLock::new(None));
        let sort_by_freq = Arc::new(AtomicBool::new(true));

        thread::Builder::new()
            .name("cedict-loader".to_string())
            .spawn(move || {
                if let Ok(loaded_freq) = EnFreqTable::load() {
                    let _ = freq_bg.set(Arc::new(loaded_freq));
                }
                if let Ok(loaded_zh_freq) = ZhFreqTable::load() {
                    let _ = zh_freq_bg.set(Arc::new(loaded_zh_freq));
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
        let zh_freq_worker = Arc::clone(&zh_freq);
        let sort_by_freq_worker = Arc::clone(&sort_by_freq);

        thread::Builder::new()
            .name("online-translator".to_string())
            .spawn(move || {
                run_worker_loop(
                    pending_bg,
                    shutdown_bg,
                    freq_worker,
                    zh_freq_worker,
                    sort_by_freq_worker,
                    on_online,
                    translate_fn,
                    debounce,
                );
            })
            .ok();

        Self {
            dict,
            enzh,
            freq,
            zh_freq,
            online_cfg,
            sort_by_freq,
            pending,
            shutdown,
        }
    }

    /// Updates the active online translation provider configuration and clears stale cache entries.
    pub fn update_online_config(&self, cfg: OnlineConfig) {
        if let Ok(mut guard) = self.online_cfg.write() {
            if *guard != cfg {
                *guard = cfg;
                online::clear_cache();
            }
        }
    }

    /// Returns true once the background CC-CEDICT dictionary has finished loading.
    #[allow(dead_code)]
    pub fn is_dict_loaded(&self) -> bool {
        self.dict.get().is_some()
    }

    /// Returns true if the lazy-loaded En->Zh multi-source dictionary is currently in memory.
    #[allow(dead_code)]
    pub fn is_enzh_loaded(&self) -> bool {
        self.enzh.read().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Unloads lazily-loaded offline dictionaries (`EnZhDict`) to reclaim memory while idle.
    /// Returns `true` if a loaded dictionary was actually dropped.
    pub fn unload_lazy_dicts(&self) -> bool {
        if let Ok(mut guard) = self.enzh.write() {
            return guard.take().is_some();
        }
        false
    }

    fn ensure_enzh_loaded(&self) -> Option<Arc<EnZhDict>> {
        if let Ok(guard) = self.enzh.read() {
            if let Some(ref loaded) = *guard {
                return Some(Arc::clone(loaded));
            }
        }
        if let Ok(mut guard) = self.enzh.write() {
            if let Some(ref loaded) = *guard {
                return Some(Arc::clone(loaded));
            }
            if let Ok(loaded) = EnZhDict::load() {
                let arc = Arc::new(loaded);
                *guard = Some(Arc::clone(&arc));
                return Some(arc);
            }
        }
        None
    }

    /// Updates whether Zh->En online & offline results are ranked by English corpus frequency.
    pub fn set_sort_by_frequency(&self, enabled: bool) {
        self.sort_by_freq.store(enabled, Ordering::Release);
    }

    /// Performs an immediate in-memory offline lookup.
    /// - `ZhToEn`: uses CC-CEDICT without loading `EnZhDict`.
    /// - `EnToZh`: lazily loads `EnZhDict` (Strategy A) and fuses it with CC-CEDICT.
    pub fn search_offline(&self, query: &str, sort_by_freq: bool) -> Vec<Candidate> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }

        match detect_direction(trimmed) {
            TranslationDirection::ZhToEn => match self.dict.get() {
                Some(dict) => dict.search_with_freq(
                    trimmed,
                    self.freq.get().map(|a| a.as_ref()),
                    self.zh_freq.get().map(|a| a.as_ref()),
                    sort_by_freq,
                ),
                None => Vec::new(),
            },
            TranslationDirection::EnToZh => {
                let enzh_results = self
                    .ensure_enzh_loaded()
                    .map(|d| d.search(trimmed, sort_by_freq))
                    .unwrap_or_default();
                let cedict_results = self
                    .dict
                    .get()
                    .map(|dict| {
                        dict.search_with_freq(
                            trimmed,
                            self.freq.get().map(|a| a.as_ref()),
                            self.zh_freq.get().map(|a| a.as_ref()),
                            sort_by_freq,
                        )
                    })
                    .unwrap_or_default();
                fuse_offline_en_to_zh(enzh_results, cedict_results, sort_by_freq)
            }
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
    zh_freq: Arc<OnceLock<Arc<ZhFreqTable>>>,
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
                let rank_enabled = sort_by_freq.load(Ordering::Acquire);
                match detect_direction(trimmed) {
                    TranslationDirection::ZhToEn => {
                        if let Some(freq_table) = freq.get() {
                            annotate_and_sort_online_candidates(
                                &mut candidates,
                                freq_table,
                                rank_enabled,
                            );
                        }
                    }
                    TranslationDirection::EnToZh => {
                        annotate_and_sort_online_en_to_zh_candidates(
                            &mut candidates,
                            zh_freq.get().map(|a| a.as_ref()),
                            rank_enabled,
                        );
                    }
                }
                on_online(request_id, candidates, None);
            }
            Err(err) => on_online(request_id, Vec::new(), Some(err)),
        }
    }
}

#[inline]
fn is_generic_online_primary(pos: Option<&str>) -> bool {
    matches!(
        pos,
        Some("線上翻譯" | "DeepL" | "Google API" | "MyMemory" | "Gemini" | "AI 翻譯")
    )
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
        c.freq_kind = Some("en_zipf");
    }

    if !sort_by_freq || candidates.len() <= 1 {
        return;
    }

    let keep_primary_first = candidates.first().is_some_and(|c| {
        is_generic_online_primary(c.pos.as_deref()) && c.text.split_whitespace().count() >= 3
    });

    let start_idx = if keep_primary_first { 1 } else { 0 };
    candidates[start_idx..].sort_by(|a, b| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)));
}

fn annotate_and_sort_online_en_to_zh_candidates(
    candidates: &mut Vec<Candidate>,
    zh_freq: Option<&ZhFreqTable>,
    sort_by_freq: bool,
) {
    if let Some(zh_table) = zh_freq {
        for c in candidates.iter_mut() {
            if c.freq_score.is_none() {
                let score = zh_table.phrase_zipf_x10(&c.text);
                c.freq_score = Some(score);
                c.freq_label = freq_label(score);
                c.freq_kind = Some("zh_zipf");
            }
        }
    }

    if sort_by_freq && candidates.len() > 1 {
        let keep_primary_first = candidates.first().is_some_and(|c| {
            is_generic_online_primary(c.pos.as_deref())
                && (c.source_text.split_whitespace().count() >= 3
                    || (c.text.chars().count() >= 3 && c.freq_kind != Some("zh_sense")))
        });

        let start_idx = if keep_primary_first { 1 } else { 0 };
        candidates[start_idx..].sort_by(|a, b| {
            let a_prio = en_to_zh_online_priority(a);
            let b_prio = en_to_zh_online_priority(b);
            b_prio
                .cmp(&a_prio)
                .then_with(|| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)))
                .then_with(|| {
                    let a_sense = u8::from(a.freq_kind == Some("zh_sense"));
                    let b_sense = u8::from(b.freq_kind == Some("zh_sense"));
                    b_sense.cmp(&a_sense)
                })
        });
    }

    candidates.truncate(online::MAX_ONLINE_EN_TO_ZH_RESULTS);
}

#[inline]
fn en_to_zh_online_priority(c: &Candidate) -> u8 {
    if c.freq_kind == Some("zh_sense") && c.freq_score.unwrap_or(0) >= 30 {
        2
    } else if c.freq_score.unwrap_or(0) > 0 {
        1
    } else {
        0
    }
}

/// Fuses offline `EnZhDict` and CC-CEDICT En->Zh results:
/// - When `EnZhDict` has exact/lemmatized hits (`match_tier == 0`), those stay primary at
///   `match_tier = 0` while non-duplicate CC-CEDICT entries are appended as supplemental
///   `match_tier >= 1`, preventing reverse-gloss noise (e.g. `book -> 著`, `run -> 辦/持`)
///   from outranking curated dictionary senses.
/// - Otherwise (proper nouns, phrases, or typing prefixes), smoothly merges CC-CEDICT exact
///   matches first followed by `EnZhDict` prefix matches and remaining CC-CEDICT entries.
fn fuse_offline_en_to_zh(
    enzh_results: Vec<Candidate>,
    cedict_results: Vec<Candidate>,
    sort_by_freq: bool,
) -> Vec<Candidate> {
    if enzh_results.is_empty() {
        let mut out = cedict_results;
        out.truncate(MAX_OFFLINE_EN_TO_ZH);
        return out;
    }
    if cedict_results.is_empty() {
        let mut out = enzh_results;
        out.truncate(MAX_OFFLINE_EN_TO_ZH);
        return out;
    }

    let has_enzh_exact = enzh_results.iter().any(|c| c.match_tier == 0);
    let mut results = Vec::with_capacity(MAX_OFFLINE_EN_TO_ZH);
    let mut seen: HashSet<String> = HashSet::with_capacity(MAX_OFFLINE_EN_TO_ZH * 2);

    if has_enzh_exact {
        for c in enzh_results {
            if seen.insert(c.text.to_lowercase()) {
                results.push(c);
                if results.len() >= MAX_OFFLINE_EN_TO_ZH {
                    return results;
                }
            }
        }
        for mut c in cedict_results {
            if !seen.insert(c.text.to_lowercase()) {
                continue;
            }
            c.match_tier = c.match_tier.max(1);
            results.push(c);
            if results.len() >= MAX_OFFLINE_EN_TO_ZH {
                break;
            }
        }
        return results;
    }

    // No EnZhDict exact hit: put any CC-CEDICT exact hits (tier 0) first, then blend prefix/sub matches.
    let mut cedict_rest = Vec::new();
    for c in cedict_results {
        if c.match_tier == 0 {
            if seen.insert(c.text.to_lowercase()) {
                results.push(c);
                if results.len() >= MAX_OFFLINE_EN_TO_ZH {
                    return results;
                }
            }
        } else {
            cedict_rest.push(c);
        }
    }

    let mut tail = Vec::with_capacity(enzh_results.len() + cedict_rest.len());
    for c in enzh_results {
        if seen.insert(c.text.to_lowercase()) {
            tail.push(c);
        }
    }
    for c in cedict_rest {
        if seen.insert(c.text.to_lowercase()) {
            tail.push(c);
        }
    }

    if sort_by_freq && tail.len() > 1 {
        tail.sort_by(|a, b| {
            a.match_tier
                .cmp(&b.match_tier)
                .then_with(|| b.freq_score.unwrap_or(0).cmp(&a.freq_score.unwrap_or(0)))
                .then_with(|| {
                    let a_dict = u8::from(a.freq_kind == Some("zh_dict"));
                    let b_dict = u8::from(b.freq_kind == Some("zh_dict"));
                    b_dict.cmp(&a_dict)
                })
        });
    }

    let remaining = MAX_OFFLINE_EN_TO_ZH.saturating_sub(results.len());
    results.extend(tail.into_iter().take(remaining));
    results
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
        assert!(rev.iter().all(|c| {
            c.freq_score.is_some()
                && matches!(c.freq_kind, Some("zh_dict") | Some("zh_zipf"))
        }));
    }

    #[test]
    fn strategy_a_lazy_loads_enzh_only_on_en_to_zh_and_unloads_cleanly() {
        let (done_tx, done_rx) = mpsc::channel();
        let translator = Translator::with_translator(
            Box::new(|_, _, _| {}),
            Some(Box::new(move || {
                let _ = done_tx.send(());
            })),
            Box::new(|_| Ok(Vec::new())),
            Duration::from_millis(20),
        );

        // Startup: EnZhDict must NOT be loaded
        assert!(!translator.is_enzh_loaded());

        done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("CC-CEDICT should finish loading in background");
        assert!(translator.is_dict_loaded());
        assert!(
            !translator.is_enzh_loaded(),
            "background CC-CEDICT load must not eagerly load EnZhDict"
        );

        // Zh->En query must NOT load EnZhDict
        let zh_res = translator.search_offline("電腦", true);
        assert!(!zh_res.is_empty());
        assert!(
            !translator.is_enzh_loaded(),
            "Zh->En query must keep EnZhDict unloaded"
        );

        // First En->Zh query lazily loads EnZhDict
        let en_res = translator.search_offline("computer", true);
        assert!(!en_res.is_empty());
        assert!(
            translator.is_enzh_loaded(),
            "En->Zh query should lazily load EnZhDict"
        );

        // Idle unload drops EnZhDict cleanly
        assert!(translator.unload_lazy_dicts());
        assert!(!translator.is_enzh_loaded());
        assert!(!translator.unload_lazy_dicts());
    }

    #[test]
    fn fuse_offline_en_to_zh_prioritizes_enzh_exact_and_demotes_cedict_noise() {
        let mk = |text: &str, pos: &str, score: u8, kind: &'static str, tier: u8| Candidate {
            text: text.to_string(),
            source_text: "book".to_string(),
            pos: Some(pos.to_string()),
            source: "offline",
            note: None,
            freq_score: Some(score),
            freq_label: freq_label(score),
            freq_kind: Some(kind),
            match_tier: tier,
        };

        let enzh = vec![
            mk("書", "名詞", 74, "zh_dict", 0),
            mk("預訂", "動詞", 62, "zh_dict", 0),
        ];
        let cedict = vec![
            mk("著", "詞典", 76, "zh_zipf", 0),
            mk("書", "詞典", 68, "zh_zipf", 0),
            mk("冊子", "詞典", 40, "zh_zipf", 0),
        ];

        let fused = fuse_offline_en_to_zh(enzh, cedict, true);
        assert_eq!(
            fused.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["書", "預訂", "著", "冊子"]
        );
        assert_eq!(fused[0].match_tier, 0);
        assert_eq!(fused[0].freq_kind, Some("zh_dict"));
        assert_eq!(fused[1].match_tier, 0);
        // Supplemental CC-CEDICT entries are demoted to tier 1
        assert_eq!(fused[2].match_tier, 1);
        assert_eq!(fused[3].match_tier, 1);

        // When EnZhDict only has prefix matches (tier 1), CC-CEDICT exact match (tier 0) leads
        let enzh_prefix = vec![mk("台灣省", "名詞", 48, "zh_dict", 1)];
        let cedict_exact = vec![
            mk("台灣", "詞典", 60, "zh_zipf", 0),
            mk("台海", "詞典", 42, "zh_zipf", 1),
        ];
        let fused_prefix = fuse_offline_en_to_zh(enzh_prefix, cedict_exact, true);
        assert_eq!(
            fused_prefix.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["台灣", "台灣省", "台海"]
        );
        assert_eq!(fused_prefix[0].match_tier, 0);
        assert_eq!(fused_prefix[1].match_tier, 1);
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
                    freq_kind: None,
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
            freq_kind: None,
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

    #[test]
    fn online_en_to_zh_sorts_cross_pos_by_zh_sense_and_falls_back_to_zh_freq() {
        let zh_freq = ZhFreqTable::from_tsv_reader("銀行\t55\n堤岸\t36\n冷門詞\t20\n".as_bytes())
            .unwrap();

        let mk = |text: &str, pos: &str, score: Option<u8>, kind: Option<&'static str>| Candidate {
            text: text.to_string(),
            source_text: "run".to_string(),
            pos: Some(pos.to_string()),
            source: "online",
            note: None,
            freq_score: score,
            freq_label: score.and_then(freq_label),
            freq_kind: kind,
            match_tier: 0,
        };

        let mut cands = vec![
            mk("運行", "線上翻譯", Some(70), Some("zh_sense")),
            mk("溶化的", "形容詞", None, None), // unscored in dt=bd -> fallback zh_zipf (0)
            mk("冷門詞", "形容詞", None, None), // unscored in dt=bd -> fallback zh_zipf (20)
            mk("渚", "名詞", Some(26), Some("zh_sense")),
            mk("堤岸", "名詞", None, None), // fallback zh_zipf (36), still behind zh_sense >= 30
            mk("岸", "名詞", Some(39), Some("zh_sense")),
            mk("執行", "動詞", Some(54), Some("zh_sense")),
            mk("跑步", "動詞", Some(41), Some("zh_sense")),
        ];

        annotate_and_sort_online_en_to_zh_candidates(&mut cands, Some(&zh_freq), true);

        let order: Vec<&str> = cands.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            order,
            vec!["運行", "執行", "跑步", "岸", "堤岸", "渚", "冷門詞", "溶化的"]
        );
        // Verify fallback entries got zh_zipf metadata
        let bank_emb = cands.iter().find(|c| c.text == "堤岸").unwrap();
        assert_eq!(bank_emb.freq_score, Some(36));
        assert_eq!(bank_emb.freq_label, Some("一般"));
        assert_eq!(bank_emb.freq_kind, Some("zh_zipf"));

        // Verify sort_by_freq = false keeps original order while still annotating fallback zh_zipf
        let mut unsorted = vec![
            mk("岸", "名詞", Some(39), Some("zh_sense")),
            mk("堤岸", "名詞", None, None),
            mk("執行", "動詞", Some(54), Some("zh_sense")),
        ];
        annotate_and_sort_online_en_to_zh_candidates(&mut unsorted, Some(&zh_freq), false);
        assert_eq!(
            unsorted.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["岸", "堤岸", "執行"]
        );
        assert_eq!(unsorted[1].freq_score, Some(36));
        assert_eq!(unsorted[1].freq_kind, Some("zh_zipf"));

        // Verify high-weight entry past index 24 survives cross-POS sort before truncation to 24
        let mut many: Vec<Candidate> = (0..30u8)
            .map(|i| mk(&format!("低頻詞{i}"), "名詞", Some(10 + (i % 15)), Some("zh_sense")))
            .collect();
        many.push(mk("核心動詞", "動詞", Some(62), Some("zh_sense")));
        annotate_and_sort_online_en_to_zh_candidates(&mut many, Some(&zh_freq), true);
        assert_eq!(many.len(), 24);
        assert_eq!(many[0].text, "核心動詞");
    }
}
