# Changelog

All notable changes to **QuickZhEn** are documented in this file.

## [26_1231_1] - 2026-12-31
### Fixed
- **Explicit Shutdown Message Handling on Popup Window** (`src/window.rs`):
  - Handled `WM_QUERYENDSESSION` (returning `1`) and `WM_ENDSESSION` (`w_param != 0` → `std::process::exit(0)`) directly in `popup_subclass_proc` via `should_exit_on_end_session` so an open or pinned popup exits immediately during Windows shutdown/restart instead of falling through while `WM_CLOSE` only hides the window.
  - Added unit test `end_session_shutdown_helper_only_exits_when_ending_true` (`68` total unit tests passing).
### Added
- **Embedded Windows `VERSIONINFO` & Application Icon Resource** (`build.rs`):
  - Added host-architecture Windows SDK `rc.exe` lookup (`find_rc_exe`) and UTF-16 LE resource compilation (`compile_windows_resources`) embedding `assets/app.ico` and `VERSIONINFO` (`ProductName`, `FileDescription`, `CompanyName`, `InternalName`, `OriginalFilename`, `FileVersion`, `ProductVersion`) into `quick-zh-en.exe` so Windows displays proper product identity in Task Manager, File Explorer, and shutdown prompts.

## [26_1220_1] - 2026-12-20
### Added
- **Topbar Pin-on-Top Button (圖釘固定最上層)** (`ui/index.html`, `src/window.rs`, `src/main.rs`):
  - Added a dedicated pushpin toggle button (`#pinBtn`) next to Settings (`⚙`) in the topbar. When pinned (highlighted upright amber pin), QuickZhEn stays floating on top of other windows, does not auto-hide when clicking outside or after dragging, and stays open when selecting/copying/pasting translations (showing brief inline confirmation feedback).
  - Tracked `WM_ACTIVATE` (`WA_ACTIVE` / `WA_CLICKACTIVE` `lParam`) via Win32 subclassing so switching back from another app into a pinned window updates the target `prev_hwnd` for reliable auto-paste.
  - Updated global hotkey toggle behavior while pinned: pressing `Alt+Space` when unfocused brings focus back to the input box in place without moving or closing the popup; pressing it while focused (or pressing `Esc` / unpinning) closes the window cleanly.
  - Added `IpcRequest::SetPinned` unit tests and `should_hide_on_deactivate` pinned-state assertions (`67` total unit tests passing).

## [26_1215_7] - 2026-12-15
### Changed
- **Updated Default & Quick-Select Gemini Models to `gemini-3.8-flash` + Gemini 4 Lineup** (`src/translator/online.rs`, `src/config.rs`, `ui/index.html`):
  - Updated the default Google Gemini official model from `gemini-2.5-flash` to `gemini-3.8-flash` (the active entry-tier GA model for new AI Studio accounts), updated `OPENAI_SEND_RECV_TIMEOUT_MS` to `15000`, raised `maxOutputTokens` to `2048`, and added `"thinkingConfig": { "thinkingLevel": "LOW" }` automatically for `gemini-3.8-*` and `gemini-4-*` models for faster, low-latency translation.
  - Replaced legacy quick-select pills with `Gemini 3.8 Flash` (`gemini-3.8-flash`), `Gemini 3.5 Flash-Lite` (`gemini-3.5-flash-lite`), `Gemini 4 Hydrogen` (`gemini-4-hydrogen`), `Gemini 4 Neon` (`gemini-4-neon`), and `Gemini 4 Carbon` (`gemini-4-carbon`), and updated OpenAI-compatible presets accordingly.

## [26_1215_6] - 2026-12-15
### Fixed
- **Settings UI `.hidden` Display Bug & Cross-Provider Field Leakage** (`ui/index.html`):
  - Added global `.hidden { display: none !important; }` rule so inactive provider fields (Experimental warning notice, OpenAI presets, Base URL, Model, and API Key/Email controls) cleanly collapse instead of rendering simultaneously.
  - Cleared incompatible `online_api_base_url` / `online_api_model` values when switching providers or collecting IPC payloads.
### Added
- **Native Google Gemini 2 / 3 Official API Support** (`src/config.rs`, `src/translator/online.rs`, `src/translator/mod.rs`, `ui/index.html`):
  - Added first-class `OnlineProvider::Gemini` (`Google Gemini 官方 API（Gemini 2 / 3）`) calling `POST <base_url>/models/<model>:generateContent` with `x-goog-api-key`, `system_instruction`, `responseMimeType: "application/json"`, `maxOutputTokens: 1024`, and `thought: true` reasoning-part filtering (`parse_gemini_response`).
  - Added 1-click Gemini model pills (`Gemini 3 Flash`, `Gemini 3.1 Pro`, `Gemini 2.5 Flash`, `Gemini 2.5 Pro`, `Gemini 2.0 Flash`) plus manual model ID and optional custom/proxy URL inputs, `離線+Gemini` topbar badge, and `66` total passing Rust unit tests (including native Gemini WinHTTP localhost mock verification).

## [26_1215_5] - 2026-12-15
### Added
- **Bring Your Own Key (BYOK) Multi-Provider Online Translation** (`src/config.rs`, `src/translator/online.rs`, `src/translator/mod.rs`):
  - Added `OnlineProvider` selection (`builtin_free`, `mymemory`, `deepl`, `google_cloud`, `openai_compat`) with backward-compatible `#[serde(default)]` fields (`online_provider`, `online_api_key`, `online_api_base_url`, `online_api_model`).
  - Generalized Windows native `WinHTTP` client (`winhttp_request`) to support `GET`/`POST`, both `https://` and `http://` (for local Ollama / LM Studio), custom ports/headers/JSON bodies, and sanitized HTTP error reporting without ever leaking API keys.
  - Added DeepL Official API (auto-selecting `api-free.deepl.com` for `:fx` keys or `api.deepl.com`), Google Cloud Translation v2 API, MyMemory standalone mode, and OpenAI-compatible Chat Completions (OpenAI, Gemini, DeepSeek, local Ollama).
  - Added end-to-end WinHTTP localhost mock server tests (`63` total unit tests passing).
- **Settings UI Provider Switcher & Live Connection Test** (`ui/index.html`, `src/window.rs`, `src/main.rs`):
  - Added provider dropdown, experimental endpoint disclaimer notice, 1-click presets (`OpenAI`, `Gemini`, `DeepSeek`, `Ollama`), masked API key toggle, inline **測試連線** button with latency feedback, and provider-specific topbar badge (`離線+DeepL` / `離線+Google API` / `離線+AI API` / `離線+MyMemory`).
- **Online Endpoint Disclaimer** (`README.md`, `THIRD_PARTY_NOTICES.md`):
  - Added transparent Terms of Service and rate-limit disclaimers for the default unofficial endpoint and instructions for switching to BYOK or 100% offline mode.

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
