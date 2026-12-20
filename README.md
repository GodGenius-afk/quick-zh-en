# QuickZhEn — 快捷雙向中英翻譯

[![Windows 10/11](https://img.shields.io/badge/Platform-Windows%2010%2F11%20(x64%20%7C%20ARM64)-0078D6?logo=windows)](https://github.com/GodGenius-afk/quick-zh-en/releases)
[![Rust](https://img.shields.io/badge/Rust-2021%20MSVC-DEA584?logo=rust)](Cargo.toml)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![CI](https://github.com/GodGenius-afk/quick-zh-en/actions/workflows/ci.yml/badge.svg)](https://github.com/GodGenius-afk/quick-zh-en/actions/workflows/ci.yml)

**QuickZhEn** 是一款專為 Windows 10／11（x64 & ARM64）打造的極致輕量 Spotlight 風格**雙向中英即時翻譯工具**。以純 Rust 原生 Win32 API 與延遲載入 WebView2 實作，兼顧 **0ms 離線查詞**、**常用度與詞義代表度排序**、**微軟注音 IME 防誤觸**，以及 **背景待機 0 個 WebView2 子程序、~1.3–2.2 MiB 常駐記憶體** 的極低資源佔用。

> *Lightweight, Spotlight-style Windows bidirectional Traditional Chinese ⇄ English translator built in Rust with multi-dictionary offline ranking, live Google/MyMemory sense enrichment, Bopomofo IME protection, and near-zero background memory.*

---

## 核心特色

- **自動雙向偵測（中文 ⇄ 英文）**：
  - **中翻英（`Zh → En`）**：離線 CC-CEDICT（113,872 詞條）0ms 即時出字 + 線上 Google 翻譯（`dt=t&dt=bd` 含詞性同義詞）與 MyMemory 250ms 防抖備援，並依 **Google 英文語料庫前 60,000 字 Zipf 詞頻** 將最常用單字排在最前面（標註 `極常用`／`常用`／`一般`／`罕見`）。
  - **英翻中（`En → Zh`）**：融合 **ECDICT + WordNet COW + CC-CEDICT** 與 **OpenCC `s2twp` 台灣正體在地化**（64,967 核心詞頭 + 48,029 詞形還原），離線即可呈現真實詞性（名詞／動詞／形容詞…）與詞形自動還原（如 `running → run`、`went → go`）；線上同時結合 Google `dt=bd` 詞義代表度權重與 60,000 詞繁體中文詞頻排序（支援反譯碰撞過濾與最多 24 筆可捲動釋義）。
  - **自備官方翻譯 API（BYOK）與連線測試**：支援於設定頁面自由選擇 **Google Gemini 官方 API（Gemini 3.8 / 4，預設 `gemini-3.8-flash` 低延遲推理＋一鍵切換模型與自訂 URL）**、**DeepL 官方 API**、**Google Cloud Translation v2 API**、**MyMemory 公開 API**、**OpenAI 相容／自訂端點**（OpenAI、Gemini、DeepSeek、本機 Ollama）或預設公共端點，並內建即時 **「測試連線」** 驗證適配性；亦可一鍵切換為 **100% 純離線模式**。
- **長句自動多行展開**：偵測到輸入或翻譯為句子／長片語時，自動展開多行完整顯示譯文與原文（不以 `...` 截斷），短單字則維持精簡 Spotlight 單行卡片。
- **極速鍵盤流 & 微軟注音相容**：
  - 預設全域快捷鍵 `Alt + Space`（可在設定自訂）於滑鼠所在螢幕置中喚出。
  - 前端嚴格監聽 `compositionstart/end` 與 `e.isComposing || e.keyCode === 229`，**微軟注音選字按 `Enter` 絕不誤觸送出**。
  - `↑` / `↓` 選詞、`Enter`（或 `Alt + 1~9`）複製並自動切回原前景視窗貼上（`SendInput Ctrl+V`）、`Ctrl + Enter` 僅複製、`Esc` 或點擊其他軟體關閉。
- **左上角專屬拖曳把手、圖釘置頂 & 原生 Win32 失焦偵測**：
  - 僅按住介面左上角「四方向箭頭」可自由拖曳視窗位置，不影響輸入框選字或點擊。
  - 右上角內建 **「圖釘」置頂固定按鈕**，開啟後視窗常駐於其他視窗最上層，點擊外部或貼上結果時不自動隱藏（再按一次或按 `Esc` 解除）。
  - 透過 `comctl32` 原生 Win32 Subclass 監聽 `WM_ACTIVATE(WA_INACTIVE / WA_ACTIVE)` 與 `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE`，拖曳後點擊任何其他視窗立刻隱藏、點回輸入框不會誤關，且置頂時自動追蹤上一個前景視窗方便貼回。
- **極致記憶體與單檔最佳化（策略 A）**：
  - 開機待機與只查中翻英時不載入 WebView2 與 `EnZhDict`；首次喚出／英翻中才延遲載入。
  - 隱藏超過閒置門檻（預設 `180 秒`）自動銷毀 WebView2 與卸載 `EnZhDict`，並呼叫 `SetProcessWorkingSetSize(-1, -1)` 回收記憶體。
  - 網路請求直呼 Windows 原生 `WinHTTP`，刻意不引入 `tokio` / `reqwest` / `ring`；MSVC Release 自動靜態連結 `WebView2LoaderStatic.lib`，**真正單一 `.exe`（~5.0 MB）不需外掛 DLL**。

---

## 實測資源佔用（Argus & Release Benchmark）

於 Windows 11 x64（Intel Core i5-11300H / 16 GB RAM）透過 Windows 原生採樣工具 **Argus** 與 Release (`opt-level="z"`) 實測：

| 運行狀態 | 主程序 CPU | Private 記憶體 / Working Set | WebView2 子程序 | 說明 |
| --- | :---: | --- | :---: | --- |
| **開機待機 / 閒置卸載後** | **`0.0%`** | **~1.3 – 2.2 MiB**（trim 後 WS ~0.3–6.4 MiB） | **`0` 個** | 不佔背景 CPU、磁碟讀寫為 `0` |
| **首次英翻中查詞（策略 A 延遲載入）** | 瞬間峰值 ~5–6% | `+6.96 MiB` Private Commit | 喚出時建立，180s 後歸零 | 首次載入 `EnZhDict` 僅 ~75–111 ms，後續 O(1) `< 0.1 ms` |
| **單檔可執行體積** | — | — | — | x64 `5.04 MB` / ARM64 `5.03 MB`（靜態無外部 DLL） |

---

## 下載與安裝

請前往本專案的 **[GitHub Releases](https://github.com/GodGenius-afk/quick-zh-en/releases)** 下載最新發行版（目前為 `v26_1220_1`）：

- **一般使用者（推薦）**：下載 `QuickZhEn-Setup-<版本>-Universal.exe`（自動偵測 x64 / ARM64、免 UAC 權限、繁體中文精靈介面，覆蓋安裝會自動停止舊程序）。
- **更新方式（升級舊版）**：**不需先解除安裝**，只要下載並直接執行新版 `Setup.exe`（如 `QuickZhEn-Setup-<版本>-Universal.exe`）即可原地覆蓋更新；安裝程式會自動關閉背景執行中的舊版程式、清除舊版殘留 `WebView2Loader.dll`，並完整保留 `%APPDATA%\quick-zh-en\config.json` 內的既有設定。
- **免安裝版（Portable）**：下載 `QuickZhEn-Portable-<版本>-win64-x64.zip` 或 `win64-arm64.zip`，解壓後直接執行 `quick-zh-en.exe`（僅需系統內建 Microsoft Edge WebView2 Runtime；Windows 11 已預載）。

---

## 開發環境與工具鏈（Development Environment）

本專案於以下全新建置的 Windows 原生工具鏈環境開發、交叉編譯與驗證：

| 類別 | 工具 / 版本 | 用途說明 |
| --- | --- | --- |
| **作業系統** | Windows 10 / Windows 11 (x64 & ARM64) | 目標執行與建置平台 |
| **Rust 工具鏈** | `rustc 1.100.1` / `cargo 1.100.1`（Edition 2021） | 主程式、詞典引擎、Win32 API 綁定與單元測試 |
| **Rust Targets** | `x86_64-pc-windows-msvc`、`aarch64-pc-windows-msvc` | 原生 x64 與 ARM64 雙架構編譯 |
| **C/C++ 建置工具** | Visual Studio 2026 (18) Build Tools — MSVC `14.52.37025`（含 x64 與 ARM64 建置元件） | MSVC 連結器、靜態連結 `WebView2LoaderStatic.lib` |
| **Windows SDK** | Windows 10/11 SDK `10.0.26100.0`（含 x64 與 arm64 `um` 函式庫） | WinHTTP、User32、Comctl32、Registry、SendInput |
| **Web 執行環境** | Microsoft Edge WebView2 Runtime（系統內建） | 無邊框毛玻璃 Spotlight 懸浮視窗渲染 |
| **安裝包製作** | Inno Setup `6.7.3`（`ISCC.exe` + `ChineseTraditional.isl`） | 產出 Universal / x64 / ARM64 `.exe` 安裝精靈 |
| **輔助開發與測試** | Git、Python 3.11、Microsoft Edge (Headless) | 詞庫預處理融合、UI 自動化截圖與 DOM 斷言驗證 |

---

## 開發語言與技術堆疊（Languages & Tech Stack）

| 語言 / 技術 | 負責模組 | 核心設計重點 |
| --- | --- | --- |
| **Rust** | `src/`、`build.rs` | <ul><li>`tao 0.38` + `wry 0.58` 建立無邊框透明懸浮窗與 WebView2</li><li>`windows-sys 0.59` 直呼 `WinHTTP`、`comctl32` Subclass、`SendInput`、`AttachThreadInput`、`SetProcessWorkingSetSize`（無 `tokio`/`reqwest` 肥大依賴）</li><li>Flat-Arena 單一連續 `String` + FNV-1a `HashMap<u64, u32>` 儲存 `CedictDict`（113k）與 `EnZhDict`（65k 詞頭 + 48k 詞形）</li><li>`flate2` 解壓內嵌 gzip 詞典與 60k 英／繁中詞頻表</li></ul> |
| **HTML5 / CSS3 / Vanilla JS** | `ui/index.html` | 單一內嵌檔案、**零外部 CDN**、深色毛玻璃 Spotlight 介面、注音 IME 防誤觸、雙向結果融合排序與句子自動多行展開 |
| **PowerShell 5.1** | `installer/build-installers.ps1` | 相容 Windows 內建 PowerShell 5.1 的一鍵自動化測試、雙架構靜態編譯檢查（`dumpbin`）、Inno Setup 打包與 Portable ZIP 生成腳本 |
| **Inno Setup Script** | `installer/quick-zh-en.iss` | 支援參數化版號、`/DTargetArch=universal\|x64\|arm64`、繁中精靈與舊版殘留 DLL 自動清理 |
| **Python 3.11** | 建置期資料工程與測試工具 | 融合 ECDICT + WordNet COW + CC-CEDICT + `wordfreq` / `FrequencyWords` + OpenCC `s2twp` 產出壓縮詞庫，以及 Headless Edge UI 測試 |

---

## AI 協作開發與工具聲明（AI-Assisted Development）

為秉持開源透明原則，本專案明確記錄開發過程中所使用的 AI 工具、模型與輔助系統：

- **AI 開發平台與代理人工作流**：[**Google Antigravity**](https://antigravity.google/)（採用 Plan-Execute 雙階段協作流程、`/swarm` 多代理人平行分工、`/grill-me` 需求對齊訪談）。
- **語言模型（LLM）**：**Google Gemini**（Gemini 4 Neon High，用於架構設計、Rust/Win32 實作、詞典融合腳本、單元測試編寫與開源文件整理）。
- **系統資源監測輔助（MCP）**：**Argus**（Windows 即時與歷史程序效能監測 MCP，協助驗證 CPU、Working Set、Private Memory 與 WebView2 子程序釋放行為）。
- **人類作者決策與驗收**：所有產品定位、功能需求、UI 互動細節、實機測試回饋（包含拖曳失焦修復與長句展開等實務案例）與最終版本發佈，皆由專案作者 **李尚宸（[`@GodGenius-afk`](https://github.com/GodGenius-afk)）** 主導決策與實機驗收。

---

## 本機建置與測試指南

### 1. 前置需求
- 安裝 [Rust (MSVC toolchain)](https://rustup.rs/)（`x86_64-pc-windows-msvc`；若需打包 Universal/ARM64 請額外執行 `rustup target add aarch64-pc-windows-msvc`）。
- 安裝 Visual Studio Build Tools（勾選 **Desktop development with C++**，若需編譯 ARM64 請加選 **MSVC C++ ARM64/ARM64EC build tools**）。
- *(選用，僅打包安裝檔需要)* 安裝 [Inno Setup 6](https://jrsoftware.org/isinfo.php)。

### 2. 執行單元測試（目前共 67 項）
```powershell
cargo test
```

### 3. 編譯單檔 Release 執行檔
```powershell
# x64 單檔 Release (target\release\quick-zh-en.exe)
cargo build --release

# ARM64 單檔 Release (target\aarch64-pc-windows-msvc\release\quick-zh-en.exe)
cargo build --release --target aarch64-pc-windows-msvc
```

### 4. 一鍵測試、編譯並產出全部安裝包與免安裝 ZIP
```powershell
# 產出 Universal / x64 / arm64 安裝檔與 Portable ZIP 至 release\<版號>\
powershell -ExecutionPolicy Bypass -File installer\build-installers.ps1 -Version 26_1220_1 -Target all
```

---

## 專案結構

```text
quick-zh-en/
├── Cargo.toml / Cargo.lock / build.rs   # Rust 專案設定與 WebView2Loader 建置輔助
├── src/
│   ├── main.rs                          # 單一實例檢查、事件迴圈、快捷鍵/系統匣/IPC 串接
│   ├── window.rs                        # 延遲建立 WebView2、Win32 Subclass 失焦與拖曳控制
│   ├── config.rs                        # %APPDATA%\quick-zh-en\config.json 讀寫
│   ├── autostart.rs                     # HKCU\...\Run 開機自啟動管理
│   ├── hotkey.rs                        # 全域快捷鍵註冊與失敗回滾
│   ├── paste.rs                         # 剪貼簿寫入、SendInput Ctrl+V 自動貼回與記憶體回收
│   ├── tray.rs                          # 系統匣圖示與右鍵選單
│   └── translator/
│       ├── mod.rs                       # 背景詞典載入、250ms 防抖與策略 A 延遲載入/卸載
│       ├── enzh.rs                      # 多源離線英漢詞典 EnZhDict (詞性 + 詞形還原)
│       ├── cedict.rs                    # CC-CEDICT 雙向離線詞典
│       ├── freq.rs                      # 60k 英文 & 60k 繁體中文 Zipf 詞頻表
│       └── online.rs                    # 原生 WinHTTP 多來源線上翻譯（DeepL/Google Cloud/OpenAI/MyMemory/公共端點）與連線測試
├── ui/index.html                        # 零外部依賴 Spotlight UI、IME 防護與設定面板
├── assets/                              # 壓縮離線詞庫、詞頻表與圖示
├── installer/                           # Inno Setup 腳本、繁中語系與一鍵打包腳本
├── docs/MANUAL_TEST_GUIDE.md            # 60 組雙向準確度與全功能人工測試手冊
├── .github/                             # GitHub Actions Windows CI 與 Issue 模板
├── CHANGELOG.md / CONTRIBUTING.md
└── LICENSE / THIRD_PARTY_NOTICES.md
```

---

## 線上翻譯端點免責聲明（Online Translation Disclaimer）

- **預設免費線上端點**：本專案預設之「離線＋線上」模式下，會透過 Windows 原生 WinHTTP 呼叫非官方／社群常用之免費 Google Translate 前端介面（`translate_a/single`）及公開的 MyMemory API；該端點**並非** Google Cloud Translation 官方授權或付費 API，亦不提供任何 SLA 保證。
- **服務條款與可用性風險**：自動化查詢非官方公開端點可能受限於來源端之速率限制（`HTTP 429`）、介面格式變更或服務條款（ToS）限制；使用者應自行評估使用風險並遵守相關服務條款。
- **純離線與自備官方 API Key 選項**：
  - 您可隨時於設定面板將 **「啟用線上翻譯備援」** 關閉，切換為 **100% 純離線模式**（僅使用本機內嵌多源詞典與詞頻表，不發出任何網路請求）。
  - 自 `v26_1215_5`／`v26_1215_7` 起，亦可於設定中選擇 **BYOK（自備官方 API Key）**，改用您自己申請的 **Google Gemini 官方 API（Gemini 3.8 / 4）**、**DeepL API**、**Google Cloud Translation API**、**MyMemory** 或 **OpenAI 相容／自訂 API**（OpenAI / DeepSeek / 本機 Ollama 等）。

---

## 相關文件與授權

- 人工驗收題庫與測試流程：[docs/MANUAL_TEST_GUIDE.md](docs/MANUAL_TEST_GUIDE.md)
- 版本更新日誌：[CHANGELOG.md](CHANGELOG.md)
- 貢獻指南：[CONTRIBUTING.md](CONTRIBUTING.md)
- 程式碼授權：[MIT License](LICENSE)
- 第三方詞庫與套件授權聲明：[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)
