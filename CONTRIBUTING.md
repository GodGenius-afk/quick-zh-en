# Contributing to QuickZhEn

感謝你對 **QuickZhEn** 的興趣！歡迎提交 Issue、翻譯詞庫校對或 Pull Request。

---

## 開發原則（請務必遵守）

1. **極致輕量與低背景記憶體**：
   - 保持開機待機不預先建立 WebView2、非必要大型資料結構採延遲載入並於閒置時卸載。
   - **禁止引入肥大網路／非同步執行期依賴**（例如 `tokio`、`reqwest`、`ureq`、`ring`、`openssl`）；所有 HTTP 請求請維持使用 Windows 原生 `WinHTTP`（`windows-sys`）。
2. **繁體中文（台灣用語）與微軟注音 IME 相容性**：
   - 所有介面文案預設使用繁體中文（台灣慣用語）。
   - 修改 `ui/index.html` 的鍵盤事件時，必須保留 `compositionstart` / `compositionend` 與 `e.isComposing || e.keyCode === 229` 防護，確保微軟注音選字按 `Enter` 絕不誤觸送出。
3. **零外部 CDN**：
   - `ui/index.html` 採單檔內嵌離線資源，不可引用任何外部網路字型、CSS 或 JS CDN。
4. **Windows PowerShell 5.1 相容性**：
   - `installer/build-installers.ps1` 必須維持與 Windows 內建 PowerShell 5.1 完全相容（勿使用 PowerShell 7 專屬語法如 `??`、`&&` 或三元運算子 `?:`）。

---

## 開發與測試流程

1. Fork 本專案並建立特性分支（例如 `feat/your-feature` 或 `fix/your-bug`）。
2. 完成程式碼修改後，於本機執行完整單元測試與 Release 建置確認無警告且全數通過：
   ```powershell
   cargo test
   cargo build --release
   ```
3. 若變更涉及介面或互動行為，建議依 [docs/MANUAL_TEST_GUIDE.md](docs/MANUAL_TEST_GUIDE.md) 進行手測驗證。
4. 提交 Pull Request 時請附上：
   - 修改內容與動機說明
   - `cargo test` 測試結果
   - 若有 UI 變動請附截圖；若影響記憶體或啟動耗時請附實測數據
