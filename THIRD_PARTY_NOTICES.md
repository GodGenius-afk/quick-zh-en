# Third-Party Notices and Data Attributions

QuickZhEn's Rust, HTML/CSS/JS, PowerShell, and Inno Setup source code is licensed under the [MIT License](LICENSE).
The compiled binary embeds compressed offline lexical datasets and depends on open-source crates listed below. All third-party components remain subject to their respective licenses.

---

## 1. Embedded Lexical & Corpus Datasets (`assets/`)

### CC-CEDICT (`assets/cedict_compact.tsv.gz`)
- **Source**: [MDBG CC-CEDICT](https://cc-cedict.org/wiki/) (113,872 compacted Traditional/Simplified Chinese ↔ English entries)
- **License**: **Creative Commons Attribution-ShareAlike 4.0 International (CC BY-SA 4.0)**
- **Summary**: Provides the offline Chinese-to-English dictionary and secondary English-to-Chinese compound lookup. Derivative redistributions of this dictionary dataset must comply with CC BY-SA 4.0 attribution and share-alike terms.

### ECDICT (`skywind3000/ECDICT`, fused into `assets/enzh_compact.tsv.gz`)
- **Source**: [`skywind3000/ECDICT`](https://github.com/skywind3000/ECDICT) (v1.0.28)
- **License**: **MIT License**
- **Summary**: Forms the English-to-Chinese core headwords, parts of speech, inflection lemmatization mappings, and frequency rankings in `assets/enzh_compact.tsv.gz`.

### Chinese Open Wordnet (COW) / Open Multilingual Wordnet (`omwn/omw-data`, fused into `assets/enzh_compact.tsv.gz`)
- **Source**: [`bond-lab/cow`](https://github.com/bond-lab/cow) (v1.1) / [`omwn/omw-data`](https://github.com/omwn/omw-data) (OMW-EN 2.0)
- **License**: **WordNet License / MIT License**
- **Summary**: Used at build-time to cross-validate English-to-Chinese semantic consensus scores.

### OpenCC (`s2twp` Build-Time Localization)
- **Source**: [`BYVoid/OpenCC`](https://github.com/BYVoid/OpenCC)
- **License**: **Apache License 2.0**
- **Summary**: Used at data-build time (`s2twp` phrases/characters) to localize Simplified Chinese dictionary and frequency entries into Taiwan Traditional Chinese terminology.

### English Word Frequency Table (`assets/en_freq_top60k.tsv.gz`)
- **Source**: Top 60,000 English Zipf word frequencies derived from the Google Web Trillion Word Corpus / Peter Norvig frequency data.
- **Summary**: Ranks Chinese-to-English translation candidates by modern English corpus frequency.

### Traditional Chinese Word Frequency Table (`assets/zh_freq_top60k.tsv.gz`)
- **Sources**:
  - [`rspeer/wordfreq`](https://github.com/rspeer/wordfreq) — **Apache-2.0 / CC BY-SA 4.0**
  - [Hermit Dave FrequencyWords (`zh_tw`)](https://github.com/hermitdave/FrequencyWords) — **MIT / CC BY-SA**
  - [`fxsjy/jieba` (`dict.txt.big`)](https://github.com/fxsjy/jieba) — **MIT License**
- **Summary**: Merged, normalized, and localized to 60,000 Taiwan Traditional Chinese terms for offline ranking and sense sanity gating.

---

## 2. Installer Translations (`installer/`)

- **`installer/ChineseTraditional.isl`**: Traditional Chinese translation file distributed with [Inno Setup](https://jrsoftware.org/isinfo.php) (Inno Setup License).

---

## 3. Rust Crate Dependencies (`Cargo.toml` / `Cargo.lock`)

QuickZhEn builds with standard open-source Rust crates (primarily **MIT** / **Apache-2.0** dual-licensed):
- `tao` — Cross-platform window & event loop library
- `wry` — WebView2 binding for Windows
- `global-hotkey` — Global shortcut registration
- `tray-icon` — System tray icon and menu
- `arboard` — Clipboard access
- `flate2` — Gzip decompression for embedded dictionaries
- `serde` / `serde_json` — Configuration and IPC serialization
- `windows-sys` — Raw Windows WinHTTP, Win32 Subclassing, Registry, Threading, and SendInput bindings

---

## 4. Online Translation Endpoints Notice

- **Default Free Online Mode (`builtin_free`)**: When online fallback is enabled with the default provider, QuickZhEn queries the unofficial community Google Translate web endpoint (`translate.googleapis.com/translate_a/single`) and falls back to the public [MyMemory Translated API](https://mymemory.translated.net/doc/spec.php). The Google endpoint is **not** an official Google Cloud API, carries no uptime or format guarantees, and may be subject to rate limiting (`HTTP 429`) or provider terms restrictions. Users may disable online lookup at any time for 100% offline operation.
- **Bring Your Own Key (BYOK Official Providers)**: When configured with a user-supplied API key (DeepL API, Google Cloud Translation v2 API, OpenAI-compatible endpoints, or MyMemory email), all requests are sent directly from the user's machine to the selected provider endpoint under that provider's Terms of Service and billing/quota rules. API keys are stored only in the local user config (`%APPDATA%\quick-zh-en\config.json`).
