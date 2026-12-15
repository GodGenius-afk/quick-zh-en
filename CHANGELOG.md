# Changelog

All notable changes to **QuickZhEn** are documented in this file.

## [26_1215_4] - 2026-12-15
### Added
- **Auto-Expanding Multi-Line Sentence Layout** (`ui/index.html`): Automatically detects multi-word phrases and sentences (both Zh→En and En→Zh) and expands the row vertically to display the complete translation and source text without `...` truncation, neatly placing POS and frequency badges below the translated text while preserving compact single-line rows for individual words.

## [26_1215_3] - 2026-12-15
### Fixed
- **Post-Drag Click-Outside Auto-Hide & Focus Handling** (`src/window.rs`, `src/main.rs`): Replaced `tao` `WindowEvent::Focused(false)` handling with native `comctl32` Win32 window subclassing (`WM_ENTERSIZEMOVE`, `WM_EXITSIZEMOVE`, `WM_ACTIVATE(WA_INACTIVE)`) plus `GetForegroundWindow()` / `GetAncestor(GA_ROOT)` ownership checks. Clicking another window or the desktop after dragging now hides the popup immediately without stealing focus back or misfiring when clicking back into the input box.
- **Auto-Close Settings on Save** (`ui/index.html`): Saving settings cleanly returns to the search view upon success while staying open with inline feedback on errors.

## [26_1215_2] - 2026-12-15
### Added
- **Multi-Source Offline English-to-Chinese Dictionary (`EnZhDict`)** (`assets/enzh_compact.tsv.gz`, `src/translator/enzh.rs`): Fused **ECDICT**, **Chinese Open Wordnet (COW / OMW-EN)**, **CC-CEDICT**, and **OpenCC `s2twp`** localization (64,967 English headwords + 48,029 `@inflected -> lemma` lemmatizations), providing real POS tags, Taiwan Traditional Chinese prioritization, and suffix fallback.
- **Strategy A Lazy-Loading & Idle Unloading** (`src/translator/mod.rs`, `src/main.rs`): Keeps `EnZhDict` unloaded at startup and during Zh→En queries (zero extra idle memory), loads on demand for En→Zh, and unloads alongside WebView2 after `idle_unload_secs` (180s default).
### Fixed
- **Online Back-Translation Collision Guard** (`src/translator/online.rs`, `src/translator/cedict.rs`): Implemented `BackMatch::{Unique, Ambiguous}`, character-by-character `CedictDict::to_simplified_fallback`, and a `ZhFreqTable` sanity gate (`< 28`) so rare characters no longer inherit high sense scores from common synonyms (e.g. `apple`/`蘋`, `screen`/`幔賬`, `spring`/`彈黃`).

## [26_1215_1] - 2026-12-15
### Added
- **Chinese Commonality & Word-Sense Ranking**:
  - Embedded 60,000-entry Taiwan Traditional Chinese word frequency table (`assets/zh_freq_top60k.tsv.gz`).
  - Parallel Google `tl=zh-TW` + `tl=zh-CN` `dt=bd` `parts[3]` sense-weight retrieval and cross-POS ranking, expanding En→Zh display capacity to 24 scrollable results.
- **Top-Left 4-Way Arrow Drag Handle** (`ui/index.html`, `src/window.rs`): Exclusive drag handle on the top-left of the bar while keeping the rest of the UI non-draggable, preserving position when opening Settings.
- **One-Click Static Single-EXE Release Pipeline** (`installer/build-installers.ps1`, `installer/quick-zh-en.iss`): Parameterized versioned builds for Universal, x64, and ARM64 installers plus Portable ZIPs with `dumpbin` static-linking verification (zero `WebView2Loader.dll` needed).

## [0.1.0] - 2026-12-07
### Added
- Initial release of **QuickZhEn**: silent system-tray Windows Rust translator with global hotkey (`Alt+Space`), automatic Zh⇄En direction detection, offline CC-CEDICT + 60k English Zipf corpus ranking, online Google Translate (`dt=t&dt=bd`) & MyMemory fallback via native WinHTTP, Microsoft Bopomofo IME protection, `SendInput` auto-paste, lazy WebView2 initialization with idle unload, and Inno Setup packaging.
