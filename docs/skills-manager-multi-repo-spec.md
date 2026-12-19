# Skills Manager Fork 開發規格：中央庫支援多個 Git 專案

## 0. 給 Claude Code 的工作方式

- 先讀完本文件和專案根目錄的 `REVIEW.md`，再動手。
- 一次只做一個階段。每個階段先提出實作計畫，我確認後才改程式。
- 標示【需求】的是我要的行為；標示【建議】的是討論中提出、**我還沒逐項確認**的設計，實作前列出來讓我確認。
- 第 9 節的「待決定事項」遇到時要問我，不要自行假設。
- 程式位置依據 commit `8bce085df8c209923a1dd79dc5777d5ca8a1cf5d`（版本 1.45.0，MIT）。行號是約略值，以函式名稱為準。
- 第 3、5–7 節的分析**只來自閱讀原始碼，沒有執行過 App**。如果實際行為和文件不同，以程式為準並告訴我。
- 第一件工作是 4.1 的相依套件安全更新。
- 第 11 節是**我自己**要手動檢查的清單。不要代我勾選；每完成一步，提醒我現在該檢查哪幾項。

## 1. 背景與目標

上游專案：<https://github.com/xingkongliang/skills-manager>（Tauri 2、React 19 + TypeScript、Rust、SQLite，另有 CLI `skills-manager-cli`，和 App 共用資料庫與中央庫）。

目前的問題：App 安裝或匯入的 skill 都是**複製**進中央庫（git 安裝會丟掉 `.git`），App 對來源 repo 只能拉、不能推。在專案裡改過的 skill，無法直接回到自己的 GitHub repo 做版控。

【需求】

1. 中央庫目錄用來放多個 skill repo 的 `git clone`（例如 `skills-ios`、`skills-android`、`skills-common`），App 載入所有 repo 裡的 skill。
2. 用 App 把 skill 以軟連結部署到專案（例如 `~/workspace/ios-my-app`）。我或 AI Agent 在專案裡做的修改和新增（寫在連結的 skill 資料夾內的檔案）直接落在 clone 裡，可以版控並推回各自的 repo，不需要手動複製。
3. App 要記錄中央庫裡 clone 了哪些 git repo。
4. 中央庫監控改成檢查各 repo 有沒有 git diff，提醒我去提交和上傳。
5. 之後加入 git 功能，由 AI 協助 commit 和 review。
6. 別人的好 skill：下載、修改後放進自己的 repo 版控。更完善的 git 功能做好後，可以用 `git rebase` 等方式跟進上游，覺得好的內容再手動移植到自己的 repo。
7. 不需要 App 現有的「備份」功能。

## 2. 目標結構

```text
~/.skills-manager/skills/            ← 中央庫（位置可在 App 中改）
├─ .skills-manager/                  ← App 的中繼資料（維持現狀）
├─ skills-ios/                       ← git clone
│  ├─ .git/
│  └─ ios-swiftui-review/SKILL.md
├─ skills-android/                   ← git clone
├─ skills-common/                    ← git clone
└─ some-installed-skill/SKILL.md     ← App 原本方式安裝的 skill（行為不變）

~/workspace/ios-my-app/.claude/skills/ios-swiftui-review
    → 軟連結到 skills-ios/ios-swiftui-review
```

注意：新增一個全新的 skill 資料夾時，要建在某個 clone 裡（再部署到專案）。直接建在專案 `.claude/skills/` 下的新資料夾仍是專案自己的檔案，不會進 repo（下一輪的做法見 5.7）。

**職責劃分**（2026-12-02 確認）

- **中央庫**：所有 skill 的根目錄。我的 skill 放在各主題的 clone 裡，由我和 git 管理檔案；別人或官方的 skill 放在最外層，由 App 管理（更新中心）。
- **App**：管理 skill 和專案、全域 agent 之間的關聯和狀態（部署、Preset、標籤）。Git 專案的 skill 一律以軟連結部署，在專案裡的修改直接落在 clone。
- **專案和全域 agent 資料夾**：只放從中央庫部署出去的連結。

## 3. 現有程式的相關行為

路徑相對於 `src-tauri/src/`。

| 位置 | 目前行為 | 影響 |
|---|---|---|
| `core/app_state.rs` `initialize_store_inner` | 啟動時只依中繼資料重建索引，不掃描新資料夾。CLI 也走初始化流程 | 手動 clone 的 skill 不會出現 |
| `core/sync_metadata.rs` `reindex_from_metadata_unlocked`（約 162） | 中繼資料沒有的紀錄會刪除；資料夾不存在（約 220）也刪除 | 切分支、改資料夾名稱會失去 preset 成員和標籤 |
| 同上（約 235） | `source_ref` 只有 `import`、`local` 沿用資料庫值，其他取自中繼資料 | 新來源類型的欄位必須寫進中繼資料 |
| `commands/git_backup.rs` `reconcile_skills_index_unlocked`（約 1332） | 中繼資料不完整時掃描中央庫（深度 6、略過 `.git`），把未知 skill 登記成 `import`。只由備份相關流程呼叫 | 掃描邏輯可參考；它沒有 `skip_current_dir`，skill 內的巢狀 `SKILL.md` 會被另外登記 |
| `core/installer.rs` `install_skill_dir_to_destination` | 來源解析後就是目的地時不動作；否則**刪掉整個目的地**再複製，複製時略過 `.git` 和軟連結 | 目的地若是 repo 根目錄，`.git` 會被刪掉 |
| `commands/projects.rs` `import_project_skill_to_center_internal`（約 1101，UI「更新中心」） | 比對到中央庫的 skill 就整個覆寫（受 force 檢查） | 可能蓋掉 clone 裡未提交的修改 |
| `commands/agent_workspace.rs` `import_agent_local_skill_to_center`（約 232） | 同樣會覆寫中央庫 | 同上 |
| `commands/skills.rs` `delete_managed_skills_by_ids`（約 983） | 移除部署後 `remove_dir_all` 中央庫資料夾。CLI `skills remove` 也走這裡 | 會刪掉 clone 裡的檔案 |
| `commands/skills.rs` `set_git_source_internal`（約 2615） | 讀到的程式沒有限制原本的來源類型；內容不同時 force 可覆寫 | 新類型必須明確擋掉 |
| `commands/skills.rs` `update_git_skill_internal`、`reimport_local_skill_internal`、`relink_local_skill_source`、`detach_local_skill_source` | 已用來源類型限制（git/skillssh 或 local/import） | 新類型會被擋，需補測試 |
| `commands/skills.rs` `check_skill_update_internal_with_remote`（約 3009） | 未知類型落到 `_`，狀態為 `unknown` | 需新增分支 |
| `core/file_watcher.rs` | 監看中央庫等目錄，但只來自 `.git/` 的事件會被丟掉（約 263–283） | commit、push 後畫面不會自己更新 |
| `core/git_backup.rs` | 備份把中央庫當成一個 repo（`git add -A`）；還原用 `read-tree --reset -u` | 和巢狀 clone 衝突（子 repo 只會被記成 gitlink） |
| `core/auto_backup.rs` `run_round_blocking`（約 200） | 中央庫沒有 `.git` 或沒有遠端時不動作 | 不啟用備份就不會執行 |
| `core/sync_engine.rs` `target_dir_name` | 部署名稱＝skill 資料夾名稱 | 不同 repo 的同名資料夾會撞在一起 |
| `core/central_repo.rs` `copy_dir_recursive`、`move_by_copy` | 搬移中央庫時沒有過濾 `.git`（讀原始碼） | 預期 clone 能完整搬移，需測試 |

資料庫 `source_type` 是 `TEXT NOT NULL`、沒有 CHECK 限制（`core/migrations.rs`，目前 `LATEST_VERSION = 9`）。現有類型：`git`、`skillssh`、`local`、`import`、`well-known`。

## 4. 階段 0：安全更新與開發環境

Fork 和 clone 由我完成。接下來依序做 4.1 → 4.2 → 4.3。**4.2 的資料隔離完成前，不要執行 `cargo test` 或啟動 App。**

### 4.1 相依套件安全更新

掃描日期 2026-11-29，commit `8bce085`。

規則：

- 用 `npm ci` 安裝，不要用 `npm install`。
- 任何情況都不要用 `npm audit fix --force`。
- `cargo update` 必須在第一次編譯本專案**之前**執行。舊版 `libz-sys`（≤1.1.30）在特定條件下（Unix、搭配新版 `cc`），建置時會把環境變數寫進 `target/`。
- 稽核結果出現惡意套件（Malware）公告時，立刻停止，不要安裝或編譯，先告訴我。
- 結果和下面「預期結果」不同時，列出差異給我，不要自行處理。

在專案根目錄依序執行：

```bash
git status                        # 開始前應該是乾淨的
node -v && npm -v && cargo -V

# 前端：先只改鎖定檔，檢查後才安裝
npx -y npm@11 audit fix --package-lock-only --ignore-scripts   # 仍有漏洞時結束碼為 1，屬預期
npm audit --package-lock-only
npm ci
npm audit signatures
npm run build && npm test && npm run lint

# Rust：cargo update 只改 Cargo.lock
(cd src-tauri && cargo update)
cargo install cargo-audit --locked
(cd src-tauri && cargo audit)
```

預期結果（之後執行時，版本和公告數量可能已經不同）：

| 項目 | 更新前 | 更新後 |
|---|---|---|
| 前端有漏洞的套件 | 26 | 1 個 moderate（`i18next`） |
| Rust 漏洞公告 | 46 | 7（`zip` 2.6.1 六則、`libsqlite3-sys` 0.28.0 一則） |
| `vite` | 7.3.1 | 7.3.8 |
| `react-router` | 7.13.1 | 7.18.7 |
| `libz-sys` | 1.1.24 | 1.1.33 |

- `package.json` 不應該有變動；`package-lock.json` 的下載來源應全部是 `registry.npmjs.org`。
- `cargo audit` 另有停止維護、yanked 等警告，本次不處理。
- 已驗證：前端更新後 build、161 個測試、lint 通過。**未驗證**：套件簽章（掃描環境連不到驗證服務）、Rust 更新後的編譯和測試。
- Rust 編譯因版本要求失敗時（`Cargo.toml` 宣告 1.77.2，新版套件可能需要更新的 Rust），回報錯誤訊息和選項。退回舊的 `Cargo.lock` 會帶回舊漏洞，需要我同意。
- 完成後只提交 `package-lock.json` 和 `src-tauri/Cargo.lock`，單獨一個 commit，提交前讓我確認。

暫緩項目（需要升大版本、可能要改程式，**先問我**）：

| 套件 | 需要的版本 | 目前判斷 |
|---|---|---|
| `zip` | 9.0.5 以上 | 讀原始碼：App 用自己的解壓縮函式，沒看到呼叫 `extract()`、串流讀取器或使用加密壓縮檔。改解壓縮相關程式時要維持這一點 |
| `libsqlite3-sys`（經由 `rusqlite`） | 0.39.0 以上 | 需要有人讓 App 開啟特製的資料庫檔案 |
| `i18next` | 下一個大版本 | 之後處理 |

### 4.2 資料隔離

【建議】照第 8 節設定。完成並經我確認後，才執行 `cargo test` 和啟動 App。

### 4.3 停用上游自動更新

【建議】`src-tauri/tauri.conf.json` 的 updater endpoint 指向上游 release，fork 版要停用或改掉（一併檢查更新檢查入口：`src-tauri/src/lib.rs`、`src-tauri/src/commands/settings.rs`、`src/views/Settings.tsx`、`src/context/AppContext.tsx`、`src/lib/tauri.ts`），否則可能被官方版覆蓋。同時檢查 `.github/workflows/` 的發布流程是否需要停用。

## 5. 階段 1：安全地使用多個 Git 專案

### 5.1 探索 skill

【建議】

- 啟動時（在中繼資料重建之後）和手動「重新掃描」時，掃描中央庫中的巢狀 git repo。判斷方式：skill 資料夾到中央庫根目錄之間（不含根目錄）有 `.git`（目錄或檔案）。
- 深度和上述掃描一致；遇到 skill 資料夾就不再往下走；略過 `.git`、`.skills-manager`，以及 App 替換時產生的 `.<name>.staged-*`、`.<name>.backup-*`。
- clone 根目錄本身就有 `SKILL.md` 時，整個 repo 視為一個 skill。
- 不在巢狀 repo 裡的資料夾維持原行為。
- 已有紀錄且位於 clone 內的 `import`／`local` skill 轉成 `repo`，保留原本的 id（preset、標籤不丟）。
- 新紀錄必須寫入中繼資料（`sync_metadata`），否則下次啟動會消失。
- 掃描要拿 `RepoLock`；啟動和 CLI 每次都會跑，只對新增或有變動的 skill 做雜湊。

### 5.2 新來源類型 `repo`（畫面顯示「Git 專案」）

【建議】

- 欄位：`source_ref` = origin URL（沒有遠端時留空）、`source_subpath` = skill 在 repo 內的相對路徑、`source_branch` = 目前分支。重新掃描時更新。URL 若內含帳號密碼或 token，儲存和顯示前要去除。
- `repo` skill 停用：App 更新、重新匯入、重新指定來源（set-source）、批次更新、自動更新。後端要擋，不能只藏按鈕；CLI 也一樣。
- 不要沿用 `import`：「重新匯入」會整個替換資料夾，skill 在 repo 根目錄時可能毀掉 `.git`。
- 原本五種來源類型行為完全不變。

需要逐一檢查來源類型判斷的位置：

- Rust：`commands/skills.rs`（約 443、461、852、870、1761、1803、1935、2142、2243、2367、2810、3025）、`core/sync_metadata.rs`（約 235）、`core/skill_auto_updater.rs`、`bin/skills-manager-cli.rs`（約 1982、2065、2079）、`commands/projects.rs`（約 1159）、`commands/agent_workspace.rs`（約 272）。
- 前端：`src/components/{ChannelPills,AddSkillsSheet,SkillDetailPanel}.tsx`、`src/views/{Dashboard,MySkills,InstallSkills}.tsx`、`src/lib/{tauri.ts,skillChannels.ts,skillSource.ts}`、`src/context/AppContext.tsx`。
- 翻譯：`src/i18n/{en,es,ko,zh,zh-TW}.json` 都要加（`npm run lint` 會檢查）。

### 5.3 Git 專案清單

【需求】記錄中央庫裡有哪些 clone。

【建議】每筆包含資料夾名稱、origin URL、目前分支；以磁碟掃描結果為準，同時保存上次已知清單，資料夾不見時顯示「遺失」。階段 1 由我自己在終端機 `git clone`，App 只做偵測和記錄。

### 5.4 保護 clone 裡的檔案

【建議】

- **刪除**：~~對 `repo` skill 只移除部署和 App 紀錄，不刪 clone 裡任何檔案；記入忽略清單，避免下次掃描又加回來，並提供取消忽略。UI 文字要說清楚。~~
  【已確認 2026-12-12】改成：`repo` skill 的資料夾還在 clone 裡時，App 和 CLI 都不刪，說明要到 repo 刪檔案（刪掉後下次掃描就清掉紀錄）。資料夾不在了（repo 遺失、不在目前分支）才能「移除紀錄」。不再有忽略清單；舊的 `repo-ignored.json` 不刪也不讀。
- **遺失**：資料夾不存在時（切分支、改名、移走）不刪紀錄，標成「遺失」，保留 preset 和標籤；資料夾回來就恢復。套用 preset 時略過並回報。一併檢查 `db_library_is_intact` 在有遺失紀錄時的行為。已知限制：改資料夾名稱會變成「舊的遺失＋新的 skill」。**（已實作；顯示和清除規則由 5.6 修訂）**
- **更新中心**（專案和全域兩條路徑，含 CLI `--force`）：目的地是 `repo` skill 時
  - 來源就是同一個資料夾（軟連結）：維持不動作。
  - 目的地是 repo 根目錄：一律拒絕。
  - 其他情況：列出會被改動和刪除的檔案，明確確認後才覆寫；有未提交修改時加強警告。完成後類型維持 `repo`。
- **同名**：不同 repo 有同名 skill 資料夾（或 skill 名稱相同）時在 UI 標示；部署到同一個目標時明確拒絕並說明原因，不能靜默覆蓋。
- **備份**：不啟用。偵測到中央庫內有巢狀 clone 時，擋下啟用備份和快照還原；中央庫根目錄已經有備份用的 `.git` 時提示我處理，不要自動刪除。不要大量移除備份程式碼，方便日後合併上游。**（2026-12-03 修訂：先隱藏備份並停止自動備份，階段 3 確認哪些 git 程式要重用後，再刪除其餘部分）**
- **copy 模式**：`repo` skill 以軟連結為主。copy 模式（Antigravity、Windows 連結失敗的退路）下，專案裡的修改不會回到 clone，UI 要標示；覆寫有改動的副本前要確認。**（由 5.6 修訂：`repo` skill 不理會「預設同步模式」設定）**

### 5.5 階段 1 驗收

在暫時目錄建立測試用 repo（含本機 bare repo 當遠端），不碰真實資料：

1. 中央庫放兩個 clone，啟動後所有 skill 出現，類型為 `repo`；重開 App 仍在。
2. 部署到測試專案後，經由軟連結改檔和新增檔案，在 clone 的 `git status` 看得到。
3. 更新、重新匯入、set-source、批次和自動更新對 `repo` skill 都被拒絕，檔案不變。
4. 刪除後 clone 檔案完全保留，重新掃描和重開後不會自動回來。**（2026-12-12 起：資料夾還在時 App 不刪，見 5.4）**
5. 切到沒有某 skill 的分支再啟動：顯示遺失、preset 和標籤保留；切回後恢復。
6. 「更新中心」未確認時不改任何檔案；repo 根目錄 skill 一律拒絕，`.git` 完好。
7. 巢狀 `SKILL.md` 不會變成第二個 skill；同名 skill 有警告。
8. 搬移中央庫位置後，各 clone 的 `git log`、`git status` 正常，部署連結指向新位置。
9. 原本五種來源的既有測試全部通過。

### 5.6 階段 1 修訂：skill 跟著分支走

2026-12-02 討論後確認，取代 5.4「遺失」的顯示方式。

**背景分析**

- **分支的用途**：skill repo 的分支多半是短期的（試改、走 PR），最後會合回 main。一個 clone 同時只能停在一個分支，所有專案共用中央庫的同一份 clone，所以切到試改分支時，**所有用到這個 repo 的專案都在用試改版**（階段 2 要提醒）。
- **長期不同版本不用分支**：改用不同資料夾（例如 `swiftui-review-legacy`）或在 skill 內容裡寫條件。真的需要同時用兩個分支時，才考慮 git worktree（延後，見下方「不做」）。
- **工具慣例**：VS Code、Obsidian、GNU Stow、chezmoi 等都以「目前 checkout 的內容」為準，不顯示其他分支的檔案。
- **為什麼還要保留紀錄**：Preset、標籤、部署關聯只存在 App 裡，git 管不到。資料夾一不見就刪紀錄，切回來就得重新設定（原版行為），已部署的連結也會變成 App 不認得的東西。

**規則**

- **R1 顯示**：資料夾在磁碟上的 skill 正常顯示。卡片標示「repo · 分支」，例如「skills-ios · main」。不在目前分支的 skill（狀態 `missing`）從技能庫、Preset 畫面、首頁統計和同名標示中**隱藏**；套用 Preset 時略過，不算失敗。
- **R2 保留或清除**：skill 不在磁碟上、但所屬 repo 還在時，檢查 HEAD、本機分支、遠端分支、**tag** 的 commit 裡是否還有這個 skill 資料夾（含 `SKILL.md`）：
  - 任一個有：隱藏，保留紀錄。
  - 都沒有：清除紀錄，方式同「移除紀錄」（DB、中繼資料、Preset、標籤），並移除 **App 自己部署、指向這個 skill** 的失效連結；其他檔案不碰。
  - 讀取 git 發生任何錯誤：不清除。
  - git stash 不算。
- **R3 repo 遺失**：整個 clone 不見（被刪、改名、搬走、外接硬碟沒接）時**不自動清除、不自動接回**：
  - 該 repo 的 skill 照樣顯示，卡片變淡並標「repo 遺失」，提示到設定頁處理。
  - 「設定 → Git 專案」該 repo 標「遺失」，提供「重新連結」和「忘記」。
  - 「重新連結」：由我選中央庫裡的資料夾。App 用 repo 身分（origin URL；沒有遠端時用第一個 commit 的編號）核對是不是同一個 repo，不是就拒絕並說明。接上後紀錄、Preset、標籤~~、忽略清單~~（2026-12-12 拿掉）搬到新路徑，App 部署出去的連結改指向新位置。
  - 「忘記」：清除這個 repo 所有 skill 的紀錄和 App 部署的連結。
- **R4 檢查時機**：啟動、檔案變動自動重新掃描、手動「重新掃描」。刪除分支或 tag 只改 `.git`，可能要等下次掃描才清除。
- **設定頁的隱藏清單**：每個 repo 列出「不在目前分支」的 skill 和它在哪些分支或 tag（例如「new-skill：只在 dev」「old-skill：只在 tag v1.0」），可以手動「移除紀錄」。
- **copy 模式**：`repo` skill 不理會「預設同步模式」的「複製」設定，一律用軟連結。已經用副本部署的，改成連結前比對內容，副本有改動就拒絕並列出，不覆蓋。Antigravity 的例外規則維持上游原樣（我不用 Antigravity）。CLI `list` 照樣列出隱藏的 skill，標示「不在目前分支」。

**已知限制**

- 在同一個 repo 裡把 skill 資料夾改名，等於刪除＋新增，Preset 和標籤不會帶過去。
- 專案的 skill 資料夾只能放一層（見 5.8），不同 repo 的同名 skill 不能部署到同一個專案。

**不做**

- 自動接回搬走的 clone（改由 R3 手動重新連結）。
- 資料夾改名偵測。
- git worktree 支援（等真的需要兩個專案同時用不同分支時再做）。

**驗收**（測試用 repo）

1. 只在 dev 的 skill：切回 main 後從技能庫消失、Preset 畫面看不到；切回 dev 後出現，Preset 和標籤還在。
2. 刪掉 dev 分支後重新掃描：紀錄清除，App 部署的失效連結被移除，我手動放的同名資料夾沒被動到。
3. 從 dev 開 dev-v2 再刪掉 dev：紀錄保留。只在遠端分支或 tag 上：保留。
4. 新寫的 skill 沒 commit 就刪掉：清除。刪了資料夾但還沒 commit：保留。
5. clone 改名：skill 標「repo 遺失」；在設定頁重新連結後恢復，Preset、標籤、專案連結都正常。選錯 repo 時被拒絕。
6. 「忘記」遺失的 repo：紀錄和 App 部署的連結都清除。
7. 預設同步模式設成「複製」：`repo` skill 仍以軟連結部署；一般 skill 照設定用副本。

### 5.7 下一輪：在專案裡新增的 skill

2026-12-02 確認，排在 5.6 之後做。

專案的 skill 資料夾只有一層，又混著各主題的 skill，所以 App 無法自己判斷新 skill 屬於哪個 repo，**一律由我選**。

- **新增時選 repo**（建議的日常做法）：在專案頁「新增 skill」時先選 repo，App 直接建在那個 clone 裡，同時在專案放連結。
- **加入 Git 專案**（Claude 已經在專案裡寫好 skill 時）：在專案頁對「只在專案裡」的 skill 選 repo，App 把資料夾搬進 clone，原位置換成連結。同類做法：GNU Stow `--adopt`、rcm `mkrc`、homeshick `track`。
  - 順序：檢查（repo 裡沒有同名資料夾、來源是真實資料夾且有 `SKILL.md`）→ 複製進 clone 並比對雜湊 → 原資料夾改名暫存 → 建立連結 → 成功後才刪暫存。任何一步失敗都還原。
  - 專案裡同一個 skill 有多份時：內容相同就一起換成連結；不同就拒絕並列出。
  - 專案本身的 git 有追蹤這個資料夾時先警告（換成連結後，推上去的是指向本機路徑的連結）。
  - App 不替我 commit。
- 全域 agent 資料夾裡新建的 skill 用同一套做法，專案版確認好用後再加。

**【已確認 2026-12-04】修訂**

- **App 的定位**：集中版控＋按需部署。skill 由我和 AI 在 IDE、終端機、Finder 撰寫，App 不提供新建或編輯。所以**不做「新增時選 repo」**，只做「加入 Git Repo」（原稱「加入 Git 專案」）。
- **分類用標籤**：技能庫不建分類資料夾。檔案位置由來源決定；部署永遠一個 skill 一個連結（可以一次選多個）。自己的 repo 內部可以分資料夾，App 照讀。
- **放在 repo 的哪一層**：跟著 repo 原本的結構。skill 都在同一個資料夾（含 repo 根目錄）就直接放那裡；repo 還沒有 skill 時放根目錄；分散在幾個資料夾時，對話框才出現「資料夾」下拉選單，只能從已有 skill 的資料夾和 repo 根目錄選。
- **同名**：選的 repo 裡已有同名資料夾，或技能庫已有同名 skill（例如 android-skills 的 `review`），一律拒絕並說明，請我先改名。
- **Agent**：對話框提供和「從技能庫新增」相同的 Agent 勾選，預設勾好 skill 目前所在的 Agent。
- ~~**曾經移除過**：目標位置在「已移除的 Skill」清單上時，加入時自動從清單拿掉（等於「還原」）。~~（2026-12-12 拿掉：沒有這個清單了）

**【已確認 2026-12-05】撞名**

GitHub 上 skill 撞名很常見。各家做法：Vercel skills、openskills 覆蓋或詢問；skillshare 複製後加前綴（只能複製）；sync-skills、skills-sync 要求改名。同一個 Agent 資料夾裡一個名稱只能有一個 skill；我們的部署是連結，不能用「複製改名」。

- **同名部署**：技能庫可以有兩個同名 skill（在不同 clone）。部署到同一個專案時擋下，提示「要兩個都用，請在其中一個 repo 改名」。改名由我在 IDE 做。
  - 【已確認 2026-12-13】Preset 也一樣：同一個 Preset 只能有一個同名 skill（部署資料夾名稱相同，不分大小寫；不在目前分支、已搬走的不算）。
    - 在技能庫啟用第二個時，問「換成這個 Skill？」。按「替換」，Preset 裡換成這個；如果是目前套用中的 Preset，Agent 裡的連結也一起換。
    - 多選、整組啟用時略過同名的，並提示哪些沒加入。
    - 安裝時，如果目前 Preset 已有同名，就不自動加入。
    - 「同名」標籤點開會列出另一個在哪裡，點一下打開它。
    - 規則訂下前就同時在 Preset 裡的兩個：沒部署的那個標「未部署」，並說明位置被誰佔用；兩個都沒部署時都標「同名衝突」。
    - 專案的「名稱衝突」提示會點名佔用位置的 skill，請我先從專案移除它。專案這次不做一鍵替換。
- **各 Agent 副本不同**：只會發生在加入技能庫之前，很少見。不另外標示，「加入 Git Repo」時擋下並說明即可。
- **專案裡的實體資料夾和技能庫的 Git Repo skill 同名（不是連結）**：可能是舊副本，也可能是剛好同名的另一個 skill，App 分不出來。
  - 卡片標「同名，不是連結」，不再用原作者的「專案較新／已分歧」；拿掉「更新中心」。
  - 詳情可以看和技能庫那份的差異。
  - 「換成連結」：紅字提醒專案裡這份會被刪除；確認後丟到 macOS 垃圾桶（新增 Rust 套件 `trash`，已同意，加入後跑 `cargo audit`），再建連結。
  - 是另一個 skill 時，我在 Finder／IDE 改名，它就變成「僅專案」，再「加入 Git Repo」。

### 5.8 專案的 skill 資料夾只有一層

查證結果（2026-12-02，以實際版本為準）：

- Claude Code 只穩定讀取 `.claude/skills/<名稱>/SKILL.md` 這一層；「往下掃描子資料夾」的功能請求被標為不打算做。官方說的巢狀是 monorepo 子專案各自的 `.claude/skills`。
- Codex 從目前目錄往上找各層的 `.agents/skills`，會跟著軟連結；官方沒有說 skills 底下可以再分資料夾。

所以不能把整個 clone 連結到專案裡。App 逐一為 skill 建連結，把中央庫的樹狀結構轉成專案需要的單層結構，各主題的 skill 可以混在同一個專案，修改各自回到所屬 repo。代價是名稱不能重複，**建議用主題前綴命名**（例如 `ios-review`、`android-review`）。

### 5.9 掃描 clone 裡的 Agent 資料夾

【已確認 2026-12-06】階段 1 決定掃描時略過隱藏資料夾，結果只把 skill 放在 `.agents/skills` 的 repo 完全看不到。例：`Waterball-Software-Academy/skillevol` 的 23 個 skill 都在 `.agents/skills`（`.claude/skills` 是指向它的連結），App 只看到 `specs/` 裡一份同名草稿。`.agents/skills` 是很多 Agent 共用的位置，作者也常把自己開發時用的 skill 放在這裡；放在哪裡和 skill 之間有沒有相依無關。

【已確認 2026-12-06】規則（照 Vercel skills CLI）：

- **clone 有標準位置、而且裡面有 skill 時，只看標準位置**；都沒有時，照原本整個 clone 往下找（現有的 skills-ios、android-skills、ios-design 都屬於這種，結果不變）。
- 標準位置：Vercel 的清單（`skills/`、`skills/.curated/`、`.agents/skills/`、`.claude/skills/` 等，以 vercel-labs/skills `docs/creating-skills.md` 為準，2026-11-10 版），加上 App 已知 Agent 的 skill 資料夾（例如 `.cursor/skills`）。每個位置往下最多三層（`<名稱>`、`<分類>/<名稱>`、`<分類>/<分類>/<名稱>`），遇到 skill 資料夾就停。
- 連結指向同一處的位置只算一次（`.claude/skills` → `../.agents/skills`）；指到 clone 外面的不算。
- **不悄悄略過**：「Git Repo」頁列出這個 clone 被略過的 `SKILL.md`（不在標準位置的）。風險：我自己的 repo 用 `ios/`、`android/` 分類，又放了 `.claude/skills` 之類的資料夾時，`ios/` 底下會被略過。所以我自己的 repo 不放標準位置的資料夾。
- 已經有紀錄、但現在不在掃描範圍的 skill：照常顯示，不清除、不動部署（資料夾還在就是 OK）。只影響新出現的。
- 原本其他規則不變：clone 根目錄有 `SKILL.md` 時整個 repo 是一個 skill；巢狀 `SKILL.md` 是內容；其他隱藏資料夾照樣略過；監看器只忽略 `.git`。

驗收：

1. 仿 skillevol 結構的測試 repo：只找到 `.agents/skills` 下的 skill，`.claude/skills` 連結不重複；skill 內 `eval/` 裡的範例和 `specs/` 草稿不算，草稿列在「略過」。
2. 現有測試資料（skills-ios、android-skills、ios-design）掃描結果、id、部署都不變。
3. 沒有標準位置的 repo 加了 `.claude/skills` 後：原本的 skill 照常顯示、部署不變；之後新增在標準位置以外的 skill 列在「略過」。

## 6. 階段 2：Git 狀態提醒（唯讀）

【需求】提醒我哪些 repo 有修改需要上傳。

【建議】以 repo 為單位顯示，狀態可以同時存在：

| 狀態 | 意義 |
|---|---|
| ● 未提交 | 有修改，包含未追蹤檔案 |
| ↑ 未推送 | 有 commit 還沒 push |
| ↓ 有新版本 | 遠端有新 commit（需要先 fetch） |
| ✓ 已同步 | 以上皆無 |

- 另外處理：沒有 upstream 或遠端、detached HEAD、衝突或 merge／rebase 進行中、fetch 失敗（顯示錯誤和上次成功時間，**不能**顯示成已同步）。
- 可選：在 skill 清單標示是哪個 skill 有修改。
- repo 不在預設分支（通常是 main）時明顯提醒，並列出正在使用這個 repo 的專案（見 5.6 背景分析）。
- 更新時機：啟動、視窗取得焦點、檔案變動、手動重新整理。因為監看器忽略 `.git/` 事件，在外部 commit／push 後要靠焦點或手動刷新（或另外監看必要的 ref 檔）。忽略 `.git/` 是為了避免「刷新 → fetch → 事件 → 再刷新」的循環（`should_emit` 的註解），改動時不能讓它重現。
- fetch 是網路操作，不要在持有 `RepoLock` 時執行。先查 `core/git_backup.rs`、`core/git_fetcher.rs`、`core/git2_engine.rs` 有哪些可重用。
- 本階段除了 fetch 以外不改動 repo。
- 【已確認 2026-12-04】側邊欄「Git Repo」的數字只算要動手的 repo：未提交、未推送、落後、衝突或合併中、無法讀取、遺失。「Fetch 失敗」不算（斷網時每個都會算進去）。
- 【已確認 2026-12-04】技能庫卡片的「未提交」只標還沒 commit 的 skill；未推送在「Git Repo」頁看。
- 【已確認 2026-12-12】「Git Repo」頁只看狀態：有哪些 repo、分支、git 狀態、略過和不在目前分支的 skill、作者更新、遺失時重新關聯或忘記。git 操作在終端機做。
- 【已確認 2026-12-04】側邊欄獨立一頁，放在技能庫下面，名稱「Git Repo」（不再叫「Git 專案」，避免和「專案工作區」混淆）；設定頁的內容搬過去，技能庫只放「有修改」標記。
- 【已確認】切回視窗時一併掃描中央庫，不必手動「重新掃描」。

驗收：上述每種狀態各有一個用本機 bare repo 的測試。

## 7. 階段 3 之後：Git 操作與 AI 協助

### 階段 3：commit、review、push

> **已被取代（2026-12-11）**：改由 §7.1 第 6 步處理（2026-12-12 又從 App 拿掉，見該處）。commit、push、快轉拉取、本機密鑰檢查已做在 App 裡；AI review 和產生 commit 訊息不做在 App 裡，交給終端機的 Claude Code。下面保留當時的想法，僅供參考。

【需求】在 App 裡由 AI 協助 commit 和 review。

【建議】流程：看 diff → 本機檢查密鑰 → AI review 並產生 commit message → 我修改、勾選檔案、確認 → commit → 另外確認後 push。

- 密鑰檢查要在 diff 送給任何外部 AI 服務**之前**先在本機做；命中就擋下。AI 的檢查只是第二道。
- 沒有我的確認，不 commit、不 push。
- 拉取只做 fast-forward；有未提交修改或已分歧時停下來顯示狀況，不自動解衝突、不覆蓋。
- AI 或 git 失敗時顯示原始錯誤，不能回報成功。

### 階段 4（未來）：跟進上游與 rebase

> **已被取代（2026-12-11）**：改由 §7.1 處理。試用別人的 skill → 搬進自己的 repo → 追蹤作者更新，用「跟作者比」選版本對照、自己決定要拿什麼（第 7 步），不做自動合併。不再追蹤作者時自己 fork。下面保留當時的想法，僅供參考。

【需求】跟進別人 repo 的更新，挑好的部分放進自己的 repo。

【建議】

- 自己 fork 別人的 repo，加第二個 remote 追上游，用 merge 或 rebase；只要特定修改就用 cherry-pick。
- **在中央庫外的另一個 clone 做實驗**：軟連結讓專案立刻看到中央庫內容，衝突標記可能直接被 Agent 讀到。流程：練習區解衝突和測試 → push → 中央庫的 clone 拉取。rebase 後的歷史已改寫，中央庫 clone 無法 fast-forward，需要另外確認後重設，且重設前必須沒有未提交或未推送的內容。
- rebase 後推送用 `--force-with-lease`；多台機器共用時 merge 比較單純。
- 不需要追上游時，直接把檔案複製進自己的 repo 即可；commit message 記下來源 URL 和版本，並移除 App 先前安裝的那一份避免重複。
- 【已確認 2026-12-04】要用別人的 skill 又想做自己的版本：**fork 後 clone**（`origin` = 我的 fork、`upstream` = 作者）。不要直接 clone 作者的 repo 再開自己的分支：修改無處可推，只存在本機。
- 【已確認 2026-12-04】**不要用切分支來看作者的更新**：所有專案用的都是 clone 目前 checkout 的分支，切到 `main` 會讓所有專案立刻變成作者的版本，我自己加的 skill 也會隱藏。一直停在自己的分支，用 `git log 我的分支..upstream/main` 看作者新增了什麼，再 merge 或 cherry-pick 進來。
- ~~【已確認 2026-12-04】**提早做（排在 §5.7 之後）的唯讀部分**：fetch 作者的 remote（`upstream`），在 Git Repo 頁顯示「作者有 N 個新 commit 尚未合併」，以及我的修改基於作者的哪個 commit（merge-base）。~~ **2026-12-06 取消**：fork＋upstream 是「整個 repo 跟著作者走」，我的用法是「從作者 repo 挑 skill 搬進自己的 repo」，改由 §7.1 處理。fork＋upstream 仍是可行的手動做法，App 不另外支援。

### 7.1 試用別人的 skill、搬進自己的 repo、追蹤來源

【已確認 2026-12-06】方向和順序。

**我的用法**

1. 找到 skill：「安裝 Skill」搜尋，或直接用 GitHub 網址。
2. 大型多領域 repo（anthropic、vercel）只會用幾個主題的 skill；單一主題的熱門 repo 可能整組都用。兩種都**整個 clone 進技能庫試用**。
3. 部署到專案試用，和 AI 討論、修改。不好用就移除這個 clone。
4. 好用就搬進我自己的 repo（例如 `my-skills/ios/`）做版控。沒改就直接搬，改過就連同修改一起搬。
5. 之後還想知道作者有沒有更新、更新了什麼，不必一個個去看。

**查證結果**

- 主流工具（`npx skills`、`gh skill`、原作者 App 的「安裝 Skill」）：來源是 repo，安裝單位是單個 skill。更新時整份覆蓋，改過的內容會被蓋掉（原作者 App 只在「會被刪掉的檔案」時先問）。沒有「改過之後變成自己的，還能追蹤作者」。
- 「安裝 Skill」的搜尋只查得到 skills.sh 收錄的 skill。skills.sh 是排行榜，只收錄有人用 `npx skills add` 裝過的。
- 其他領域的同類做法：shadcn/ui（複製進來自己擁有，`add --diff` 看作者的更新）、vendir（只拿部分路徑，lock 檔記 commit）、Copier（記下範本版本，更新時三方合併，衝突用標記寫出）。
- skill 規範沒有「相依」欄位（agentskills issue #100、討論 #210 還在提案）。像 skillevol 這種一整組要一起用的，只能從內容（`delegate to SKILL /skillevol-define-evals`）或 README 看出來。Claude Code plugin 可以把多個 skill 包成一個，還能宣告相依，但只限 Claude Code。

**做法：試用的 clone 本身就是版控**

- 作者原版 = clone 目前的 commit；我的修改 = 未提交的修改；作者的更新 = fetch 後 `HEAD..origin/<分支>`。不另外做版控機制。
- 搬家時記下「來源 commit」。之後「作者又改了什麼」和「我和作者原版差在哪」都算得出來，有沒有改過都一樣處理。

**步驟**（依序；每步開工前再用卡片確認細節）

1. §5.9 修掃描。
2. **一整組部署**【已確認 2026-12-08】：
   - 修好「來源」篩選：Git Repo 的 skill 依 clone 分組（現在全部落在「未分類」）。「從技能庫新增」選來源 → 「全選 Skill」→「新增」就是整組部署；技能庫「依來源分組」也照 clone 分。不加新按鈕。
   - 「會呼叫」：偵測 skill 資料夾裡的 `.md`（SKILL.md、rules/、references/ 等；略過 eval/、examples/、tests/），寫成 `/名稱`、而且是同一個 clone 裡的 skill 才算，含間接呼叫。「從技能庫新增」勾了會呼叫別人、但對方沒勾時，提醒「偵測到會呼叫：…（可能不完整）」並提供「一起選」；skill 詳情列出「會呼叫」。
   - 偵測必然不完整：真的 skillevol-loop 需要 17 個，這個範圍找到 11 個、誤判 1 個（被 rules 檔提到的範例 skill），漏 7 個（執行時才決定的 mutator）。整組用的 repo 還是靠「來源」＋「全選 Skill」。
   - 【已確認 2026-12-12】改寫法規則：除了 `/名稱`，有連字號的完整名字出現就算（反引號、括號、`名稱::路徑`、中文緊貼、路徑 `.agents/skills/名稱/…` 都算）；網址裡的不算；部分名稱不算（`a-b-c` 不算 `a-b`）；沒有連字號的單字名字仍要寫 `/名稱`。
     - 原因：skillevol 有 2 個是寫成「交給 `skillevol-form-subsop`」「（skillevol-form-rule-file）」，沒有斜線，是我們規則漏掉的。
     - 改完後用真的 skillevol 實測：找到 13 個（12 個對、誤判 1 個 plan-with-class-diagram，仍是 rules 檔裡的範例），漏 5 個。
     - 漏的 5 個是 repo 本身的問題，不再改規則：skillevol-derive-script 寫成舊名字 `/skill-form-script`；skillevol-form-frontmatter、form-purpose、form-template-file、derive-script 只寫在 README 和 `specs/` 草稿的 mutation-selection.md（Rule 6），發佈的版本沒有寫。
   - 延後：Claude plugin 清單（`.claude-plugin/plugin.json`、`marketplace.json`）分組，遇到有清單的 repo 再做。
   - 【已確認 2026-12-12】技能庫「依來源分組」時，Git Repo 的 skill 依 repo 裡的資料夾分層（我把 repo 裡的資料夾當分類用，例如 general-skills/skillevol/）：
     - 每層資料夾一層，可以收合；資料夾在前、依名稱排序，skill 在後。
     - 只有一個子資料夾、本身沒有 skill 的層合成一行，例如 conorluddy/ios-simulator-skill 顯示成 `ios-simulator-skill/skills`。
     - repo 根目錄的標準資料夾（`skills/`、`.claude/skills/` 這類）不算一層。
     - 父層裡只有它一個資料夾時預設展開；搜尋時全部展開。其他來源和「來源」選單維持只有一層。
   - 【已確認 2026-12-12】每個 repo 和資料夾的標題列有開關，一次啟用或停用底下全部的 skill（只影響目前看的 Preset）。部分啟用時顯示半開；按下去先把沒啟用的啟用，全部已啟用時再按就全部停用。
3. **試用畫面（只讀）**【已確認 2026-12-08】：Git Repo skill 的詳情加兩個差異分頁：
   - 「我的修改」：作者原版 ↔ 我的版本，等於 `git diff HEAD` 加上未追蹤的檔案（不含 .gitignore 的）。
   - 「作者更新」：作者原版 → 作者最新版，等於 `git diff HEAD...上游`，只看作者改了什麼，不混進我的修改；依上次 fetch 的結果，顯示上次 fetch 時間。
   - 兩種 repo 都顯示（我的和別人的），不用標記；「我的／別人的」到第 4 步用遠端網址的帳號判斷（fork、組織的 repo 另外處理）。
   - 【已確認 2026-12-12】「Git Repo」頁每個 repo 標「我的」或「別人的」：在「設定 → Git Repo → 我的帳號」填帳號（可多個，逗號或空白分開，不分大小寫）。遠端網址的 owner 不在裡面就是別人的；組織的 repo 把組織名也填進去。沒填帳號、或沒有遠端時不標，當成我的。
   - 有差異才出現分頁，標上檔案數（超過上限顯示「200+」）；讀取失敗時分頁照樣出現並顯示原因。
   - 提醒：修改只是「未提交」，在終端機 `git pull`、`git checkout` 可能蓋掉或丟掉；作者有更新、我也有修改時，提醒先別 `git pull`。
   - 待決定（第 2 步測試時發現）：用 Preset 或技能庫開關部署時，「會呼叫」的 skill 沒一起部署也不會提醒。
4. **搬進我的 repo**：從試用 clone 勾選多個 skill（有沒有改都可以）→ 選目的 repo 和資料夾 → 複製（含修改）並比對雜湊 → 在目的 repo 記下來源（作者 URL、來源 commit、「作者路徑 → 我的路徑」）→ App 部署的連結改指向新位置 → 標「未提交」，由我 commit。同名規則照 §5.7。
   【已確認 2026-12-08】
   - 來源記錄：目的 repo 根目錄的 `.skill-sources.json`，列出所有搬進來的 skill（我的路徑、作者網址、分支、來源 commit、作者路徑）。跟著 git 走，不會部署到專案。網址去掉帳密。
   - 來源 commit：試用 clone 和上游共同的最後一個 commit（沒有上游就用 HEAD），我在試用 clone 自己 commit 的修改也算「我的修改」。
   - 複製範圍：git 看得到的檔案（已追蹤＋未追蹤，不含 .gitignore 的），和「我的修改」分頁一致；逐檔比對內容。
   - 試用那份：試用 clone 不動。原紀錄（含 Preset、標籤、部署）整個移到新位置，連結改指向新位置；試用那份重新列為新的 skill，卡片標「已搬到 …」，「從技能庫新增」不列出。整個 clone 不要了再到「Git Repo」頁移除。
   - 目的 repo：技能庫裡其他的 Git Repo 讓我選（不含來源 clone、整個 repo 就是一個 skill 的）。
   - 資料夾：從已有 skill 的資料夾選，也可以輸入新的（例如 `ios`）。App 掃描不到的位置拒絕（例如 repo 用 `skills/` 標準資料夾時，新資料夾要在 `skills/` 裡）。
   - 入口：技能庫「多選」和 skill 詳情。
   - 拒絕：不是 Git Repo skill、clone 沒有遠端網址或還沒有 commit、已經搬過、目的資料夾已有同名、技能庫有其他同名 skill、一次選了兩個同名。
5. **來源追蹤（只讀）**：App 在隱藏快取保留作者 repo（只 fetch），試用 clone 刪掉也能追蹤；照階段 2 的時機 fetch。分三類列出：我拿的 skill 有改、作者新增（只看我拿的範圍，避免大型 repo 洗版）、作者刪除或改名。可看差異（作者舊版 → 新版、我的 ↔ 作者最新）；~~「標為已看過」把來源 commit 推到作者最新~~。
   【已確認 2026-12-10】
   - 要追蹤，只提醒不強迫；每個 skill 可以「不再追蹤」（可恢復）。同類工具只有覆蓋式更新（`npx skills`、`gh skill`）；最接近的是 shadcn/ui `add --diff`、Copier。
   - 快取：App 自己的隱藏資料夾存一份作者 repo（只 fetch），技能庫看不到。第一次從試用 clone 複製，不用重新下載；試用 clone 刪不刪都能追蹤。
   - 看的地方：「Git Repo」頁在我的 repo 底下列出（有改、新增、刪除或改名）；搬進來的 skill 卡片標「作者有更新」，詳情有「作者更新」（作者舊版 → 新版）和「跟作者比」（作者最新 ↔ 我的）。
   - 「已看過」只關掉提醒，作者下次更新才再出現；來源 commit 不動，不改我的 repo。「不要這些更新」：第 7 步改成只對照不合併（2026-12-11），所以不用另外記，看完不拿就好。已看過、不再追蹤記在 App 裡。
   - 作者新增：我拿的 skill「會呼叫」的新 skill 直接列；同資料夾的其他新 skill 收成「其他新增（N）」。
   - 已完成（2026-12-11，75389f2、b33ff75）。實作時多做的決定：
     - 【建議】搬進來的 skill，詳情的「作者更新」改成看原作者（搬來時 → 最新），不再顯示我自己 repo 遠端的新 commit（那個看「Git Repo」頁的「落後 N」）；「我的修改」左邊改叫「上次提交」。
     - 【建議】「不再追蹤」只在那個 skill 有更新時出現（平常沒東西可按）；「不再追蹤（N）」裡可以「恢復追蹤」。
     - 【建議】作者改名的判斷：先看 SKILL.md 搬去哪；認不出時看其他檔案大多搬去哪；再不行找同一層新出現、`name` 一樣的 skill。都找不到才算「作者已刪除」。
     - 「會呼叫」只看我拿的 skill 在作者最新版裡直接寫的名稱（寫法規則同第 2 步，2026-12-12 起），不算間接呼叫。
6. 階段 3（commit、push）。
   > **已拿掉（2026-12-12）**：我都在終端機做 git，App 的「提交…／推送…／拉取…」（含密鑰檢查）和「標為試用中」都拿掉，「Git Repo」頁只看有哪些 repo、在哪個分支、git 狀態。試用中原本的效果改成自動套用在「別人的」repo（第 3 步）：「我的修改」連本機 commit 一起算；「未推送 N」顯示成「本機 commit N」，不算進側邊欄的數字；比較分頁叫「跟作者比」。下面保留當時的設計，僅供參考。

   【已確認 2026-12-11】
   - 拆兩半：6a 不含 AI（看差異、勾檔案、密鑰檢查、自己寫訊息、commit、push、快轉拉取）；6b 再加 AI review 和產生訊息（待決定 4 到時再問）。
   - 選檔案：按 skill 分組（`.skill-sources.json` 等不屬於 skill 的放「其他」），勾組就是整個 skill，展開可勾單檔，預設全勾。App 只 `git add` 勾的檔案。
   - 密鑰檢查：提交前在本機檢查勾選的修改，命中就擋下，顯示檔案、行號、像哪種密鑰（字串遮住）；取消勾選、改掉內容，或對那一處按「這不是密鑰」才能提交（不記住，只對這次有效）。
   - 推送：「Git Repo」頁另一個「推送…」，確認畫面列出遠端（例如 zzo30802/my-skills 的 main）和要推的 commit。只做一般 push，不強制；被拒時顯示原因。
   - 拉取：落後時出現「拉取…」，確認畫面列出會拉下來的 commit 和會變的 skill。只快轉；有未提交修改或已分歧就不做並說明，不自動合併。
   - 試用中：「Git Repo」頁可把 repo 標「試用中」（記在 App）。試用中可以提交、不能推送，「未推送 N」改叫「本機 commit N」，不算進側邊欄的數字。commit 只存在本機，搬進我的 repo 後才上 GitHub。想要備份就自己建私有的試用區 repo（例如 skills-lab）當搬家目的地。
   - 試用中的 repo，「我的修改」改成「作者原版 ↔ 我的版本」（作者原版 = 和上游共同的最後一個 commit），本機 commit 和未提交的都算，和搬家帶走的內容一致；提交對話框只列未提交的。
   - 不做：fork 試用（GitHub 上會多一堆 fork，公開 repo 的 fork 也是公開的）。以後可能做：在自己的 repo 之間搬移時保留原作者來源（從 skills-lab 搬到 my-skills）。
   - 預設：用 git 設定裡的名字和 email commit，沒設定就顯示 git 的錯誤；detached HEAD、衝突或合併進行中不能提交；訊息必填。
   - 進度：6a 已完成（2026-12-11）：6a-1 試用中標記和試用中的「我的修改」、6a-2 提交對話框＋密鑰檢查、6a-3 推送＋拉取。
   - 【已確認 2026-12-11】6b（App 裡的 AI review、產生訊息）暫不做：AI 協助交給終端機的 Claude Code（在 repo 目錄請它 review 並寫 commit 訊息，它看得到整個 repo）。以後覺得缺再補，到時候再決定接法（本機 CLI、只產生提示詞或 API）。
   【建議】
   - 按鈕：沒標的 repo 顯示「標為試用中」，標了顯示藍色「試用中」，再按一下取消。
   - 標記記在 App 的 repo 清單（`repos.json`）：重新關聯到新位置會跟著走，按「忘記」就清掉。
   - 和上游找不到共同 commit（例如作者改寫了整段歷史）時，「我的修改」顯示 git 的錯誤，不偷偷改成跟上次提交比。
   - 「提交…」只在有未提交修改時出現。對話框列每個 skill（可展開到單檔）、「差異」看上次提交 ↔ 我的版本，試用中會提醒 commit 只留在本機。
   - 密鑰檢查只看「這次新增的行」，已經在上次提交裡的不再擋。認得：私鑰、AWS、GitHub、Anthropic、OpenAI、Slack、Google 的 key，以及像 `password = "…"` 的值（`${TOKEN}`、`<your-key>`、`xxxx` 這種佔位字不算）。
   - 讀不了的檔案（不是文字或超過 1 MB）也會擋，按「仍要提交」放行，因為沒檢查不等於沒有。
   - 按提交時後端會重新檢查一次（不是用對話框裡的舊結果），所以改了檔案再按也是對的。
   - commit 失敗（例如沒設定 git 名字、hook 拒絕）時顯示 git 原文，並把勾選的檔案移回未暫存；檔案內容不動。原本就在暫存區的其他檔案保持原樣，不會被一起 commit。
   - 改動超過 500 個檔案時不列，請用終端機。
   - 「推送…」只在未推送 > 0 且不是試用中時出現；「拉取…」在落後 > 0 時出現（試用中也有，但有本機 commit 時會因為分歧而擋下）。
   - 推送到分支追蹤的遠端分支；沒有追蹤的分支推到 origin 的同名分支（確認畫面會說「遠端還沒有這個分支」），推完自動追蹤。
   - 推送的是確認畫面顯示的那個 commit；看完之後又 commit 了，就要求重看，不會多推。遠端分支被刪、或兩邊都有新 commit 時直接說明，不去試。
   - 拉取不連網，用上次 fetch 抓到的內容，快轉到確認畫面顯示的那個 commit；之後遠端又有新的也不會多拉。未提交的修改（包含沒追蹤的新檔案）會擋下拉取。
   - 拉取後重新掃描，新 skill 會出現在技能庫。
7. ~~**合併（階段 4）**：用來源 commit 做三方合併（作者舊版、作者新版、我的版本），試用中的 clone 和搬走的 skill 都適用。衝突時停下來由我決定，不能悄悄覆蓋我的修改。~~
   - 【已確認 2026-12-11】改成「像 Meld 的對照」，不做自動合併：一邊是我現在的檔案，一邊是作者或遠端的某一版，可以選比哪個 commit。要不要拿作者的改動，由我自己看完後手動改。
   - 【已確認 2026-12-11】不想再追蹤作者時，自己動手：fork 作者的 repo，切到開始修改的那個 commit，把本機 commit 推上去，再刪掉試用的 clone。App 不另外做這件事。
   - 進度：已完成（2026-12-11）。
   【建議】
   - 詳情的「跟作者比」分頁加「比對的版本」選單，列出改過這個 skill 的 commit（最新的在上面，最多 100 個），預設最新版。左邊「作者這一版」，右邊「我的版本」。
   - 搬來的 skill 比作者的版本（用 App 下載的作者 repo）；~~試用中的~~別人的 clone（2026-12-12 起）也叫「跟作者比」，比它追蹤的遠端；自己的 repo 叫「跟遠端比」。沒追蹤遠端、也不是搬來的 skill，沒有這個分頁。
   - 「我從這版開始」標在我開始修改的那一版：搬來的 skill 是搬來時的版本；clone 是和遠端共同的最後一個 commit。它比最近 100 個還舊時，仍然列在最後。
   - 作者把 skill 搬到別的資料夾後，舊版本照舊資料夾讀，新版本讀新資料夾。
   - 選到的那一版沒有這個 skill 時，我的檔案全部算新增，並說明「這一版沒有這個 skill」；完全一樣時顯示「跟這一版一樣」。
   - 「跟作者比」不再因為我的版本和作者最新版一樣就消失，因為還可以選舊版本來比；作者 repo 還沒下載時才不顯示。
   - 只能選作者或遠端歷史裡的 commit，其他的會被拒絕。

**「Git Repo」頁是技能庫 clone 的 dashboard**

【已確認 2026-12-12】
- 「Git Repo」頁保留，當技能庫裡所有 clone 的 dashboard。git 狀態之外，還有只有這裡看得到的 skill 資訊：略過的 SKILL.md、別的分支才有的 skill、搬走或不見的 clone、使用中、作者更新、我的／別人的。
- 【已確認 2026-12-15】技能庫也標出「我的」repo：
  - 標示方式：淡紫底色加左邊的紫線，分組標題另外有「我的」。
  - 【已確認 2026-12-18】依來源分組時，整個 repo（分組標題、資料夾標題和底下的 skill）合成同一塊，不再每列各一塊。不分組時，各列混在一起，所以標在每張卡片或每一列上。
  - 判斷方式同「Git Repo」頁；沒填帳號時不標，因為那時每個 clone 都算我的。
  - 不用紅色（App 裡代表錯誤）和綠色（代表啟用）。專案頁的「分歧」也是紫色，但技能庫頁沒有用到紫色。
- 「安裝 Skill」→「Git 安裝」預覽後可以選「複製選的 skill」（原本的做法，預設）或「clone 整個 repo」。
  - clone 保留 git 紀錄，出現在「Git Repo」頁，skill 立刻出現在技能庫（不會自動啟用）。
  - 資料夾名稱預設是 repo 名稱，可以改。網址指到 repo 的一部分時，仍然 clone 整個 repo；網址有分支就 clone 那個分支。
  - 先 clone 到隱藏的暫存資料夾，成功才改名；失敗或取消不留下東西。
  - 技能庫已經有從同一個 repo 複製的 skill 時，提醒會有兩份。
- App 用快轉更新技能庫裡的 clone（包含在終端機 clone 的），整個 repo 一起更新：
  - 有本機 commit、或改過 git 追蹤的檔案時不更新，只顯示落後。這時可以用「跟作者比」看作者改了什麼。
  - 只有沒追蹤的檔案（例如 `.DS_Store`）時照樣更新，那些檔案不動。作者新增同路徑的檔案時 git 會拒絕，App 顯示原因、什麼都不改。
  - 用上次 fetch 抓到的內容，不連網。更新後重新掃描技能庫。
  - 「Git Repo」頁可以更新的 repo 有「更新」按鈕。
  - 「設定」→「Skill 自動更新」→「自動套用更新」開著時，每次 fetch 後（啟動、切回視窗、按「重新整理」）自動更新。不另外在背景定時 fetch（第 9 節第 3 項不變）。
- 進度：已完成（2026-12-12）。

【已確認 2026-12-13】
- 「Git Repo」頁每個 repo 有「移除」：資料夾丟到垃圾桶（可以「放回原處」），再清掉它的 skill 紀錄、Preset、標籤和 App 部署的連結。丟垃圾桶失敗時什麼都不動。
- 有未提交的修改或本機 commit 時，確認畫面用紅字警告，但可以照樣移除；讀不到 git 狀態時也提醒。
- 放回原處後，skill 會重新出現在技能庫，但 Preset、標籤和部署要重新設定。
- 進度：已完成（2026-12-13）。

**從同類工具學到的規則**

- 來源記錄放在我的 repo 裡、跟著 git 走（vendir、Copier）；App 維護，不手動改，否則之後的合併會算錯（Copier）。
- 先看差異，不直接覆蓋（shadcn）。
- 不改作者 skill 的結構（例如把一整組合併成一個 skill 的 references）：會失去單獨入口和各自的 eval，之後也難跟進作者。

**待決定**

1. ~~同一個 clone 裡同名的 skill 怎麼處理~~ → 已決定：有標準位置就只看標準位置（§5.9）。
2. 「一整組」的單位：repo、資料夾，還是 plugin 清單。
3. ~~來源記錄檔的位置和格式~~ → 已決定：目的 repo 根目錄的 `.skill-sources.json`（第 4 步）。
4. ~~快取放哪裡；試用 clone 和快取怎麼共用~~ → 已決定：App 的隱藏快取，第一次從試用 clone 複製（第 5 步）。
5. 原作者的「安裝 Skill」要保留原樣，還是改成引導 clone 試用。
   - 【已確認 2026-12-12】先修一處：「Git 安裝」的預覽也照 §5.9，有標準位置就只列標準位置的 skill，其他的列在「略過：不在標準位置（N）」。原因：skillevol 的 `specs/` 草稿被列成第二個 skillevol-loop。其他部分仍待決定。
   - 【已確認 2026-12-12】「Git 安裝」保留複製，另外可以選「clone 整個 repo」（見上面的「「Git Repo」頁是技能庫 clone 的 dashboard」）。其他部分仍待決定。

### 7.2 skill 筆記

【已確認 2026-12-15】每個 skill 可以寫一則自己的筆記：理解之後用自己的話寫下什麼時候用、怎麼用、要注意什麼，下次回來直接看筆記，不必重讀 README。

**存放位置**
- 存在 App 的資料：資料庫的 `skill_notes`，同步寫到中央庫的 `.skills-manager/notes/<skill id>.md`。
- 檔頭記 `skill`（中央庫內的路徑）、`written_for`（寫筆記時 skill 的內容雜湊）、`updated`，下面是筆記本文。
- 只在這台電腦，跟 Preset、標籤一樣（見 §9 第 7 項）。
- 啟動重建索引時，`notes/` 存在就以檔案為準；還沒有這個資料夾時，不動資料庫。

**不寫進 skill 資料夾**
- 寫在別人的 clone 裡，git 會顯示有改動，「更新」會被擋住。
- 寫在自己的 repo，筆記會被部署到 Agent，也會推上公開 repo。

**跟著紀錄走**
- 搬進自己的 repo 時，筆記跟著複本。
- 重新連結 repo 合併重複紀錄時，保留的那筆沒有筆記，就接收另一筆的。
- 紀錄被清除時（例如「移除」整個 clone），筆記一起刪除。

**過時提示**
- skill 的內容雜湊跟 `written_for` 不同時，筆記上方顯示「寫完筆記後 skill 有更新」。
- 按「仍然正確」只更新 `written_for`，不改筆記本文和編輯時間；重新儲存筆記也會更新 `written_for`。
- 「Git Repo」頁的「更新」和「自動套用更新」做完，會立刻重算那個 clone 裡 skill 的內容雜湊。其他變動（例如自己改檔）要等下次啟動才會重算。

**畫面**
- 詳情的分頁最前面是「筆記」；有筆記時打開就停在這裡。
- 編輯時 ⌘Enter 儲存；清空後儲存就是刪除。
- 有沒存的內容時，切換分頁或關閉會問「放棄沒儲存的筆記？」。
- 技能庫的卡片和列表把 description 換成筆記的第一行（去掉 `#`、`-` 等 Markdown 符號），前面有筆記圖示；過時的圖示是黃色。
- 搜尋也比對筆記內容。

## 8. 開發與測試

需求：Node 20.19+ 或 22.12+、Rust 1.77.2+、Tauri 系統相依套件。

```bash
npm ci                     # 第一次安裝前先做 4.1
npm run tauri:dev          # 先完成下面的資料隔離
npm run lint
npm run build              # 型別檢查要用這個，tsc --noEmit 檢查不到東西
npm run test
(cd src-tauri && cargo test)
```

**資料隔離**

- 開發版預設和正式版共用 `~/.skills-manager`（`tauri.dev.conf.json` 只改 CSP）。
- 最保險：用另一個作業系統帳號開發和測試。
- macOS／Linux 可能可以用暫時的家目錄（**未驗證**）：保留 `CARGO_HOME`、`RUSTUP_HOME` 指向原位置，再用 `HOME=/tmp/sm-dev-home npm run tauri:dev`；Linux 另外確認 `XDG_CONFIG_HOME`。第一次啟動先確認 App 顯示的中央庫路徑。Windows 不適用。
- App 啟用了 single instance，開發版和官方版 identifier 相同，測試前先關掉官方版。
- **放了 clone 的中央庫不要再用官方版 App 或 CLI 開**：官方版不認得 `repo` 類型，也沒有上述刪除保護。

**程式規範（摘自 `REVIEW.md`，以原檔為準）**

- 不刪除不屬於 App 的檔案；失敗不能回報成成功。
- 寫進資料庫的內容要同步寫進 `sync_metadata`。
- 每個行為修改要有「拿掉修改就會失敗」的測試。
- 不新增 `[Unreleased]` 的 CHANGELOG 條目。
- 測試可用 `core/central_repo.rs` 的 `set_test_base_dir_override`、`set_test_home_dir_override`。

## 9. 待決定事項

1. ~~App 是否要內建「Clone repo」「移除 repo」按鈕？（本規格階段 1 只做偵測和記錄）~~ → 已決定：
   - 【已確認 2026-12-12】Clone：「Git 安裝」的預覽可以選「clone 整個 repo」（§7.1「「Git Repo」頁是技能庫 clone 的 dashboard」）。
   - 【已確認 2026-12-13】移除：「Git Repo」頁的「移除」，資料夾丟到垃圾桶（同一節）。
2. ~~掃描時要不要包含 repo 內的隱藏資料夾~~ → 已決定：略過。
3. ~~fetch 要手動，還是定時~~ → 已決定：啟動時、切回視窗且距上次超過 10 分鐘時，加上手動；不做背景定時。
4. ~~階段 3 的 AI 用哪一種~~ → 已決定：App 暫不接 AI，用終端機的 Claude Code（第 6 步）。
5. ~~要支援哪些作業系統~~ → 已決定：只支援 macOS。
6. ~~這個 fork 要不要回饋上游？要的話，新功能需先取得維護者同意。上游有相關 issue（#677 多個 git repo 作為中央庫、#440 本機超前／分歧狀態），開工前先看目前進度。~~ → 已決定（2026-12-11）：不回饋上游。
7. 匯出／匯入 Preset 和標籤：不用備份功能後，Preset、標籤、筆記（§7.2）和沒放進 git repo 的 skill 只存在本機。要不要做、匯出哪些內容、存成什麼格式、匯入時怎麼對應 skill（例如 repo 身分＋repo 內路徑）？

## 10. 對其他功能的影響

- preset、標籤、軟連結部署照舊，但 preset 和標籤只存在本機（不用備份功能就不會同步到其他電腦）。
- 非 `repo` 的 skill（特別是 `local`、`import`）不用備份就沒有版控；自己寫或改過的 skill 建議搬進自己的 git repo。
- Preset 只影響全域 agent 資料夾，不影響專案；專案的部署在專案頁另外管理。
- Cursor 也會讀 `.claude/skills`、`.codex/skills` 和 `.agents/skills`；同一個 skill 部署給多個 Agent 可能重複出現，部署後在 Cursor 用 `/` 確認。
- 【已確認 2026-12-19】拿掉首頁的「讓你的 Agent 管理 Skill」：卡片、`skills/manage-skills` 和 App 啟動時複製到 `~/.skills-manager/bin` 的 CLI。原因：平常都在 App 操作；這份 skill 是原作者的版本，不知道 fork 加的 clone、Git Repo 頁、筆記和同名規則。新版啟動時只刪 App 自己放的檔案（`skills-manager-cli`、`.version`、`.skills-manager-cli.staged`），`bin/` 空了才一起刪。CLI 本身還在 App 裡（`skills-manager.app/Contents/MacOS/skills-manager-cli`）。

## 11. 需要我手動檢查的清單（Claude Code 不要代勾）

### 開始前

- [ ] `git remote -v`：`origin` 是我的 fork，`upstream` 是原作者。不要推到 `upstream`。
- [ ] 公開 repo 的 fork 也是公開的。確認我可以接受；要私有就改用自己建立的私有 repo。
- [ ] 安裝和編譯用的終端機沒有放 API key 或 token（可用 `env` 查看，輸出不要貼給任何人或 AI）。

### 4.1 安全更新後

- [ ] `npm audit` 只剩 `i18next` 一個 moderate，沒有任何 Malware 公告。
- [ ] `npm audit signatures` 沒有回報無效或缺少的簽章（掃描時沒能驗證這項）。
- [ ] `git diff --stat` 只有 `package-lock.json` 和 `src-tauri/Cargo.lock`。
- [ ] `cargo audit` 的漏洞只有 `zip` 和 `libsqlite3-sys`；多出其他項目就先問清楚。

### 第一次編譯與啟動前後

- [ ] 官方版 App 已關閉。
- [ ] 已用另一個作業系統帳號，或確認暫時家目錄的做法有效。
- [ ] 第一次啟動後，App 顯示的中央庫路徑是測試位置，不是我的正式資料。
- [ ] `cargo test` 通過，`npm run tauri:dev` 能開啟 App。
- [ ] 沒有跳出官方版的更新提示。
- [ ] Vite 開發伺服器只綁 `127.0.0.1`：不要加 `--host`，不要改 `vite.config.ts` 的 `server.host`。

### 階段 1（在 App 上實際操作，使用測試用 repo）

- [ ] 各 clone 的 skill 都出現，標示為「Git 專案」。
- [ ] 部署到測試專案後，`ls -l` 看到連結指向 clone；在專案改檔，clone 的 `git status` 看得到。
- [ ] 技能庫裡 Git Repo 的 skill 沒有「刪除」；一次勾多個刪除時會跳過它們，確認框說明跳過幾個。在 repo 刪掉 skill 資料夾後，技能庫跟著拿掉（2026-12-12 修訂）。
- [ ] 切換分支讓 skill 消失：從技能庫隱藏，preset 和標籤還在；切回後恢復（5.6 修訂）。
- [ ] 刪掉只有它有某個 skill 的分支後，紀錄被清除，App 部署的失效連結也沒了。
- [ ] clone 改名後顯示「repo 遺失」，在設定頁重新連結後一切恢復。
- [ ] 卡片顯示「repo · 分支」。
- [ ] 「更新中心」覆寫前有確認畫面，取消後檔案沒有變。
- [ ] 搬移中央庫位置後，專案裡的連結仍然有效，各 clone 的 git 正常。
- [ ] 在 Cursor 輸入 `/`，沒有重複的 skill。

### 階段 2、3

- [ ] 實際製造未提交、未推送、遠端有新版本、斷網四種情況，顯示都正確。
- [ ] 「加入 Git Repo」後，專案裡變成連結、clone 出現未提交；被拒絕時原檔沒有變（§5.7）。
- [ ] 「換成連結」後，原資料夾在垃圾桶，可以放回原處（§5.7）。
- ~~在測試檔放一個假的金鑰字串，確認提交時就被擋下。~~（2026-12-12 拿掉提交功能）
- ~~沒有按確認就不會 commit 或 push（到 GitHub 上核對）。~~（同上）

### 試用別人的 skill（§5.9、§7.1）

- [ ] clone 一個 skill 放在 `.agents/skills` 的真實 repo（例如 skillevol），技能庫只看得到 `.agents/skills` 的 skill、不重複，「Git Repo」頁列出略過的 SKILL.md；原有 skill 和專案連結都沒變。
- [ ] 從技能庫新增時依「來源」選 skillevol 能整組「全選 Skill」；只勾 skillevol-loop 會提示它會呼叫但沒選的 skill，按「一起選」後部署，在專案裡實際跑 skillevol-loop 不缺 skill（偵測漏掉的要記下來）。
- [ ] 只勾 skillevol-loop 時，「會呼叫但未選」列出 13 個，含 skillevol-form-subsop、skillevol-form-rule-file。
- [ ] 技能庫開「依來源分組」，general-skills 底下看得到 skillevol 這層；標題列的開關可以一次啟用、停用整組，部分啟用時顯示半開。
- [ ] 「安裝 Skill」→「Git 安裝」貼 skillevol 網址按「複製並預覽」，只列 23 個 skill，「略過：不在標準位置（1）」展開是 `specs/` 下的 skillevol-loop。
- [ ] 別人的 repo 改了 skill，「我的修改」顯示的差異和 `git diff $(git merge-base HEAD @{u})` 一致（本機 commit 和未提交的都算）。
- [ ] 搬進我的 repo 後，專案連結指向新位置、來源記錄正確，原試用 clone 沒被改動。
- ~~標成「試用中」的 repo 沒有「推送…」；在自己的 repo 用「提交…」只提交勾選的檔案、「推送…」推到 GitHub、別處推新版後「拉取…」，結果和終端機 `git log`、`git status` 一致。~~（2026-12-12 拿掉）
- [ ] 在「設定 → Git Repo」填我的帳號後，「Git Repo」頁每個 repo 標的「我的」「別人的」正確；別人的 repo 有本機 commit 時顯示「本機 commit N」，不算進側邊欄數字。
- [ ] 「Git Repo」頁沒有「提交…」「推送…」「拉取…」「標為試用中」「已移除的 Skill」；在終端機 commit、push、pull 後，頁面的狀態跟著變。
- [ ] 作者推了新版後，「Git Repo」頁和卡片出現「作者有更新」，詳情的「作者更新」「跟作者比」內容正確；「已看過」後消失，作者再改又出現；刪掉試用 clone 後仍然能追蹤。
- [ ] 「Git 安裝」選「clone 整個 repo」後，repo 出現在「Git Repo」頁，skill 出現在技能庫，終端機 `git log` 有完整歷史。
- [ ] 作者推新版後，沒改過的 repo 在「Git Repo」頁有「更新」，按下後跟作者一致、新 skill 出現；改過檔案或有本機 commit 的 repo 沒有「更新」。
- [ ] 開「自動套用更新」後，切回視窗時沒改過的 repo 自動更新，並提示「已自動更新 …」。
- [ ] 「Git Repo」頁按「移除」後，資料夾在垃圾桶，技能庫和專案裡的連結都不見了；有修改的 repo 確認畫面有紅字。
- [ ] 在目前套用中的 Preset 啟用第二個 `test-driven-development`，會問「換成這個 Skill？」；按「替換」後 Preset 只剩這一個，`~/.claude/skills/test-driven-development` 指向它。
- [ ] 「同名」標籤點開列出另一個 skill 的位置，點一下打開它。
- [ ] 舊 Preset 裡同時有兩個同名的：沒部署的那個標「未部署」，滑鼠停留說明被誰佔用。
- [ ] 技能庫依來源分組時，`general-skills` 整組是同一塊淡紫底色、左邊一條紫線，標題有「我的」；別人的 repo 沒有。
- [ ] 在詳情的「筆記」寫筆記並儲存，重開 App 後還在；`~/.skills-manager/skills/.skills-manager/notes/` 有對應的 `.md`。
- [ ] 卡片和列表顯示筆記的第一行；搜尋筆記裡的字找得到這個 skill。
- [ ] 有筆記的 skill 被「更新」改到後，筆記上方出現「寫完筆記後 skill 有更新」，卡片的筆記圖示變黃；按「仍然正確」後消失。
- [ ] 新版開過一次後，`~/.skills-manager/bin/` 不見了，首頁沒有「讓你的 Agent 管理 Skill」卡片。

### 換成正式資料之前

- [ ] 每個 skill repo 都沒有未提交或未推送的內容。
- [ ] 另外複製一份現有的 `~/.skills-manager`。
- [ ] 放了 clone 的中央庫之後只用 fork 版開。

### 之後定期

- [ ] 每次合併上游更新後，重跑 `npm audit` 和 `cargo audit`。
- [ ] 知道限制：本次掃描沒有逐行審查 App 原始碼，惡意套件比對只能抓到已被發現的。
