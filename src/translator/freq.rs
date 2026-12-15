use std::collections::HashMap;
use std::io::{BufRead, BufReader};

use flate2::read::GzDecoder;

#[allow(dead_code)]
const EN_FREQ_GZ: &[u8] = include_bytes!("../../assets/en_freq_top60k.tsv.gz");
const ZH_FREQ_GZ: &[u8] = include_bytes!("../../assets/zh_freq_top60k.tsv.gz");

#[allow(dead_code)]
const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
#[allow(dead_code)]
const FNV_PRIME: u64 = 0x100000001b3;

#[allow(dead_code)]
const FUNCTION_WORDS: &[&str] = &[
    "a", "an", "the", "of", "to", "in", "on", "for", "at", "by", "with", "from", "as", "or", "and",
];

#[allow(dead_code)]
#[inline]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[allow(dead_code)]
#[inline]
fn fnv1a64_with_suffix(prefix: &[u8], suffix: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in prefix {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    for &b in suffix {
        hash ^= b as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Compact in-memory English word frequency lookup table storing Zipf × 10 scores (`1..=80`).
#[allow(dead_code)]
pub struct EnFreqTable {
    scores: HashMap<u64, u8>,
}

#[allow(dead_code)]
impl EnFreqTable {
    /// Decompresses and loads the embedded top-60k English corpus frequency table.
    pub fn load() -> Result<Self, String> {
        let decoder = GzDecoder::new(EN_FREQ_GZ);
        let reader = BufReader::with_capacity(32 * 1024, decoder);
        Self::from_tsv_reader(reader)
    }

    /// Parses a `word\tzipf_x10` UTF-8 TSV stream into an `EnFreqTable`.
    pub fn from_tsv_reader<R: BufRead>(mut reader: R) -> Result<Self, String> {
        let mut scores: HashMap<u64, u8> = HashMap::with_capacity(64_000);
        let mut line = String::with_capacity(64);
        let mut lower_buf = [0u8; 64];

        loop {
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .map_err(|e| format!("Failed to read English frequency stream: {e}"))?;
            if bytes_read == 0 {
                break;
            }

            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                continue;
            }

            let mut cols = trimmed.splitn(2, '\t');
            let (Some(word), Some(score_str)) = (cols.next(), cols.next()) else {
                continue;
            };
            let word = word.trim();
            let score_str = score_str.trim();
            if word.is_empty() || word.len() > lower_buf.len() {
                continue;
            }
            if !word.bytes().all(|b| b.is_ascii_alphabetic()) {
                continue;
            }
            let Ok(score) = score_str.parse::<u8>() else {
                continue;
            };
            if score == 0 {
                continue;
            }

            for (dst, src) in lower_buf.iter_mut().zip(word.bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            let hash = fnv1a64(&lower_buf[..word.len()]);
            scores
                .entry(hash)
                .and_modify(|existing| {
                    if score > *existing {
                        *existing = score;
                    }
                })
                .or_insert(score);
        }

        scores.shrink_to_fit();
        Ok(Self { scores })
    }

    /// Returns the number of indexed words in the frequency table.
    pub fn len(&self) -> usize {
        self.scores.len()
    }

    /// Returns true if the frequency table contains no entries.
    pub fn is_empty(&self) -> bool {
        self.scores.is_empty()
    }

    /// Looks up the Zipf × 10 frequency score (`0..=80`) for a single ASCII word,
    /// with simple English inflection fallback (`-ies` -> `-y`, `-s`, `-es`, `-ed`, `-ing`).
    pub fn word_zipf_x10(&self, word_lower: &str) -> u8 {
        if word_lower.is_empty() || word_lower.len() > 64 {
            return 0;
        }
        if !word_lower.bytes().all(|b| b.is_ascii_alphabetic()) {
            return 0;
        }

        let mut buf = [0u8; 64];
        let len = word_lower.len();
        for (dst, src) in buf.iter_mut().zip(word_lower.bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        let w = &buf[..len];

        if let Some(&score) = self.scores.get(&fnv1a64(w)) {
            return score;
        }

        // Inflection fallback: check -ies -> -y first (base length >= 3 means word length >= 5).
        if len >= 5 && w.ends_with(b"ies") {
            let hash = fnv1a64_with_suffix(&w[..len - 3], b"y");
            if let Some(&base_score) = self.scores.get(&hash) {
                return base_score.saturating_sub(2).max(1);
            }
        }

        // Strip common inflectional suffixes if remaining base has >= 3 ASCII chars.
        const SUFFIXES: &[&[u8]] = &[b"s", b"es", b"ed", b"ing"];
        for suffix in SUFFIXES {
            if len >= suffix.len() + 3 && w.ends_with(suffix) {
                let base = &w[..len - suffix.len()];
                if let Some(&base_score) = self.scores.get(&fnv1a64(base)) {
                    return base_score.saturating_sub(2).max(1);
                }
            }
        }

        0
    }

    /// Computes a frequency score (`0..=80`) for an English word or phrase gloss,
    /// stripping parenthetical notes, leading articles/infinitive `"to "`, function words,
    /// and applying a conciseness length penalty for multi-word descriptions.
    pub fn phrase_zipf_x10(&self, english: &str) -> u8 {
        let cleaned = strip_parentheticals(english);
        let stripped = strip_leading_markers(cleaned.trim());

        let mut all_tokens: Vec<String> = Vec::new();
        let mut current = String::new();
        for ch in stripped.chars() {
            if ch.is_ascii_alphabetic() {
                current.push(ch.to_ascii_lowercase());
            } else if !current.is_empty() {
                all_tokens.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            all_tokens.push(current);
        }

        if all_tokens.is_empty() {
            return 0;
        }

        let content_tokens: Vec<&str> = all_tokens
            .iter()
            .map(String::as_str)
            .filter(|tok| !FUNCTION_WORDS.contains(tok))
            .collect();

        let tokens: Vec<&str> = if content_tokens.is_empty() {
            all_tokens.iter().map(String::as_str).collect()
        } else {
            content_tokens
        };

        let mut min_score = u8::MAX;
        for tok in &tokens {
            let score = self.word_zipf_x10(tok);
            if score == 0 {
                return 0;
            }
            if score < min_score {
                min_score = score;
            }
        }

        if min_score == 0 || min_score == u8::MAX {
            return 0;
        }

        let penalty = ((tokens.len().saturating_sub(1)) * 3).min(12) as u8;
        min_score.saturating_sub(penalty).max(1)
    }
}

/// Compact in-memory Traditional Chinese word frequency lookup table storing Zipf × 10 scores (`1..=80`).
pub struct ZhFreqTable {
    scores: HashMap<u64, u8>,
}

impl ZhFreqTable {
    /// Decompresses and loads the embedded top-60k Traditional Chinese corpus frequency table.
    pub fn load() -> Result<Self, String> {
        let decoder = GzDecoder::new(ZH_FREQ_GZ);
        let reader = BufReader::with_capacity(32 * 1024, decoder);
        Self::from_tsv_reader(reader)
    }

    /// Parses a `word\tzipf_x10` UTF-8 TSV stream into a `ZhFreqTable`.
    pub fn from_tsv_reader<R: BufRead>(mut reader: R) -> Result<Self, String> {
        let mut scores: HashMap<u64, u8> = HashMap::with_capacity(64_000);
        let mut line = String::with_capacity(64);

        loop {
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .map_err(|e| format!("Failed to read Chinese frequency stream: {e}"))?;
            if bytes_read == 0 {
                break;
            }

            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                continue;
            }

            let mut cols = trimmed.splitn(2, '\t');
            let (Some(word), Some(score_str)) = (cols.next(), cols.next()) else {
                continue;
            };
            let word = word.trim();
            let score_str = score_str.trim();
            if word.is_empty() || word.len() > 64 {
                continue;
            }
            let Ok(score) = score_str.parse::<u8>() else {
                continue;
            };
            if score == 0 {
                continue;
            }

            let hash = fnv1a64(word.as_bytes());
            scores
                .entry(hash)
                .and_modify(|existing| {
                    if score > *existing {
                        *existing = score;
                    }
                })
                .or_insert(score);
        }

        scores.shrink_to_fit();
        Ok(Self { scores })
    }

    /// Returns the number of indexed Traditional Chinese entries in the frequency table.
    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.scores.len()
    }

    /// Returns true if the frequency table contains no entries.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.scores.is_empty()
    }

    /// Looks up the exact Zipf × 10 frequency score (`0..=80`) for a Traditional Chinese word.
    pub fn word_zipf_x10(&self, zh: &str) -> u8 {
        let w = zh.trim();
        if w.is_empty() || w.len() > 64 {
            return 0;
        }
        self.scores.get(&fnv1a64(w.as_bytes())).copied().unwrap_or(0)
    }

    /// Computes a Zipf × 10 frequency score (`0..=80`) for a Traditional Chinese word or phrase:
    /// 1. Direct lookup of the full string.
    /// 2. Lookup after stripping ASCII/fullwidth parenthetical annotations.
    /// 3. For multi-character Chinese compounds not directly indexed, falls back to a penalized
    ///    blend of constituent character scores (capped at 21 — below the 60k table floor — so
    ///    unindexed jargon made of common characters never outranks indexed common words;
    ///    returns `0` if any constituent CJK character is unknown).
    pub fn phrase_zipf_x10(&self, zh: &str) -> u8 {
        let trimmed = zh.trim();
        if trimmed.is_empty() {
            return 0;
        }

        let direct = self.word_zipf_x10(trimmed);
        if direct > 0 {
            return direct;
        }

        let cleaned = strip_zh_parentheticals(trimmed);
        let cleaned_trim = cleaned.trim();
        if !cleaned_trim.is_empty() && cleaned_trim != trimmed {
            let cleaned_hit = self.word_zipf_x10(cleaned_trim);
            if cleaned_hit > 0 {
                return cleaned_hit;
            }
        }

        let target = if cleaned_trim.is_empty() {
            trimmed
        } else {
            cleaned_trim
        };

        let mut char_count: usize = 0;
        let mut sum: u32 = 0;
        let mut min_score: u8 = u8::MAX;
        let mut utf8_buf = [0u8; 4];

        for ch in target.chars() {
            if !is_cjk_char(ch) {
                continue;
            }
            char_count += 1;
            let s = ch.encode_utf8(&mut utf8_buf);
            let score = self.scores.get(&fnv1a64(s.as_bytes())).copied().unwrap_or(0);
            if score == 0 {
                return 0;
            }
            sum += score as u32;
            if score < min_score {
                min_score = score;
            }
        }

        if char_count < 2 || min_score == u8::MAX {
            return 0;
        }

        let avg = (sum / char_count as u32) as u8;
        let blended = ((avg as u16 + min_score as u16) / 2) as u8;
        let penalty = (28 + (char_count.saturating_sub(2) * 2).min(8)) as u8;
        blended.saturating_sub(penalty).clamp(1, 21)
    }
}

#[inline]
fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
    )
}

fn strip_zh_parentheticals(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    for ch in input.chars() {
        match ch {
            '(' | '（' | '[' | '【' => {
                depth += 1;
            }
            ')' | '）' | ']' | '】' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ => {
                if depth == 0 {
                    out.push(ch);
                }
            }
        }
    }
    out
}

/// Maps a Zipf × 10 score (`0..=80`) to a concise Traditional Chinese frequency badge label.
#[allow(dead_code)]
pub fn freq_label(zipf_x10: u8) -> Option<&'static str> {
    match zipf_x10 {
        0 => None,
        1..=29 => Some("罕見"),
        30..=39 => Some("一般"),
        40..=49 => Some("常用"),
        50..=u8::MAX => Some("極常用"),
    }
}

#[allow(dead_code)]
fn strip_parentheticals(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth = 0usize;
    for ch in input.chars() {
        match ch {
            '(' => {
                if depth == 0 && !out.ends_with(' ') {
                    out.push(' ');
                }
                depth += 1;
            }
            ')' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ => {
                if depth == 0 {
                    out.push(ch);
                }
            }
        }
    }
    out
}

#[allow(dead_code)]
fn strip_leading_markers(input: &str) -> &str {
    const PREFIXES: &[&str] = &["to ", "the ", "an ", "a "];
    for prefix in PREFIXES {
        if let Some(head) = input.as_bytes().get(..prefix.len()) {
            if head.eq_ignore_ascii_case(prefix.as_bytes()) {
                return input[prefix.len()..].trim_start();
            }
        }
    }
    input
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_table_loads_over_40k_entries() {
        let table = EnFreqTable::load().expect("embedded en_freq_top60k.tsv.gz should load");
        assert!(
            table.len() > 40_000,
            "expected > 40,000 entries, got {}",
            table.len()
        );
        assert!(!table.is_empty());
    }

    #[test]
    fn common_words_outrank_rare_synonyms() {
        let table = EnFreqTable::load().expect("table should load");

        let computer = table.word_zipf_x10("computer");
        let microprocessor = table.word_zipf_x10("microprocessor");
        assert!(
            computer > microprocessor,
            "expected computer ({computer}) > microprocessor ({microprocessor})"
        );

        let important = table.word_zipf_x10("important");
        let salient = table.word_zipf_x10("salient");
        assert!(
            important > salient,
            "expected important ({important}) > salient ({salient})"
        );

        let forget = table.word_zipf_x10("forget");
        let oblivious = table.word_zipf_x10("oblivious");
        assert!(
            forget > oblivious,
            "expected forget ({forget}) > oblivious ({oblivious})"
        );
    }

    #[test]
    fn phrase_strips_infinitive_and_parentheticals() {
        let table = EnFreqTable::load().expect("table should load");
        let bare = table.word_zipf_x10("forget");
        let infinitive = table.phrase_zipf_x10("to forget");
        let with_note = table.phrase_zipf_x10("to forget (completely)");
        assert!(bare > 0);
        assert_eq!(infinitive, bare);
        assert_eq!(with_note, bare);
    }

    #[test]
    fn phrase_applies_length_penalty_and_handles_empty() {
        let sample = "computer\t56\npersonal\t54\nelectronic\t49\ndevice\t50\n";
        let table = EnFreqTable::from_tsv_reader(sample.as_bytes()).unwrap();

        assert_eq!(table.phrase_zipf_x10("computer"), 56);
        assert_eq!(table.phrase_zipf_x10("the computer"), 56);
        assert_eq!(table.phrase_zipf_x10("computer of device"), 47); // min(56, 50) - 3
        assert_eq!(table.phrase_zipf_x10("personal computer"), 51); // min(54, 56) - 3
        assert_eq!(table.phrase_zipf_x10("personal electronic computer"), 43); // min(54, 49, 56) - 6
        assert_eq!(table.phrase_zipf_x10("of the"), 0);
        assert_eq!(table.phrase_zipf_x10("... (note) ..."), 0);
        assert_eq!(table.phrase_zipf_x10("computer unknownjargon"), 0);
    }

    #[test]
    fn inflection_fallback_works_with_penalty() {
        let sample = "city\t52\nbox\t50\njump\t46\nwalk\t48\ncat\t45\n";
        let table = EnFreqTable::from_tsv_reader(sample.as_bytes()).unwrap();

        assert_eq!(table.word_zipf_x10("cities"), 50);
        assert_eq!(table.word_zipf_x10("boxes"), 48);
        assert_eq!(table.word_zipf_x10("jumped"), 44);
        assert_eq!(table.word_zipf_x10("walking"), 46);
        assert_eq!(table.word_zipf_x10("cats"), 43);
        // Base < 3 chars should not trigger fallback
        assert_eq!(table.word_zipf_x10("as"), 0);
    }

    #[test]
    fn freq_label_tiers_match_spec() {
        assert_eq!(freq_label(0), None);
        assert_eq!(freq_label(1), Some("罕見"));
        assert_eq!(freq_label(29), Some("罕見"));
        assert_eq!(freq_label(30), Some("一般"));
        assert_eq!(freq_label(39), Some("一般"));
        assert_eq!(freq_label(40), Some("常用"));
        assert_eq!(freq_label(49), Some("常用"));
        assert_eq!(freq_label(50), Some("極常用"));
        assert_eq!(freq_label(80), Some("極常用"));
    }

    #[test]
    fn zh_freq_table_parses_looks_up_and_falls_back_cleanly() {
        let sample = "\
銀行\t55
電腦\t58
電\t52
腦\t49
桌\t45
光\t56
";
        let table = ZhFreqTable::from_tsv_reader(sample.as_bytes()).unwrap();
        assert_eq!(table.len(), 6);
        assert!(!table.is_empty());

        // Direct lookups
        assert_eq!(table.word_zipf_x10("銀行"), 55);
        assert_eq!(table.word_zipf_x10("電腦"), 58);
        assert_eq!(table.word_zipf_x10("佡"), 0);

        // Parenthetical stripping
        assert_eq!(table.phrase_zipf_x10("銀行（金融機構）"), 55);
        assert_eq!(table.phrase_zipf_x10("銀行 (finance)"), 55);

        // Multi-char fallback: strictly below indexed corpus floor (<= 21), non-zero when all chars known
        let desk = table.phrase_zipf_x10("電腦桌");
        assert!(desk > 0 && desk <= 21, "expected penalized fallback in 1..=21 for 電腦桌, got {desk}");

        // Compound containing unknown rare char returns 0
        assert_eq!(table.phrase_zipf_x10("佡光"), 0);
        // Single unknown char returns 0
        assert_eq!(table.phrase_zipf_x10("佡"), 0);
        // Empty input returns 0
        assert_eq!(table.phrase_zipf_x10("   "), 0);
    }

    #[test]
    fn embedded_zh_table_loads_over_40k_entries_and_ranks_taiwan_terms() {
        let table = ZhFreqTable::load().expect("embedded zh_freq_top60k.tsv.gz should load");
        assert!(
            table.len() > 40_000,
            "expected > 40,000 Traditional Chinese entries, got {}",
            table.len()
        );
        assert!(table.word_zipf_x10("銀行") > table.word_zipf_x10("堤岸"));
        assert!(table.word_zipf_x10("電腦") >= table.word_zipf_x10("計算機"));
        assert!(table.word_zipf_x10("蘋果") >= 50);
        assert!(table.word_zipf_x10("軟體") > table.word_zipf_x10("軟件"));
        assert_eq!(table.word_zipf_x10("佡"), 0);
    }
}
