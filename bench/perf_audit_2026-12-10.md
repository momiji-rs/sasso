# sasso 0.22.2 編譯效能與記憶體實測

2026-12-10，commit `8d7658a`。以 flagship 的 Linux release CLI 為主，在 Apple M2 Max 上交叉檢查演算法與記憶體行為。所有原型分開在暫存 checkout 建置。

**優先改大型 map literal 的建構。** Font Awesome 單次暖編譯從 13.25 降到 4.36 ms，退休指令從 281.5M 降到 67.2M。若目標是讓不同框架普遍加速，第二條路是 profile-guided optimization（PGO）。只用 repo 的合成語料訓練，四個未參與訓練的 Linux 框架各快了 7.9–19.0%。若瓶頸是記憶體，則應以 USWDS 和 Bulma 當基準。兩者 CSS 大小相近，單次峰值 RSS 卻相差一倍。

## 現行架構的成本

SCSS parser 產生 AST，驗證 declaration 後，`Evaluator` 執行語句、載入模組、展開 callable 和巢狀規則，累積扁平的 `OutNode`。等整個 entry 求值完畢，才依模組可見性套用 `@extend`、整理 CSS import，再序列化。其中模組的讀取、解析和求值發生在 entry 的執行階段。CLI 的平行度來自獨立 entry；單一大型 entry 的求值維持順序執行。[編譯流程](../core/src/lib.rs) · [求值與擴展](../core/src/eval/mod.rs) · [CLI 工作分派](../src/main.rs)

CLI 安裝 `ScopedAlloc`。每個使用中的 native arena 預留 2 GiB 虛擬位址，第一次寫入頁面才消耗實體記憶體。在 scope 內，一般釋放不回收個別物件；最外層編譯結束時，CSS 或 map 複製到系統配置器，再重設游標、交回可重用的 region。因此 RSS、游標累計用量、仍被程式引用的資料量是三種不同指標。Rust 嵌入端選用的全域配置器會改變結果，Wasm 也有自己的容量設定。[arena 實作](../core/src/arena.rs) · [編譯結果的所有權](../core/src/lib.rs)

### 代表性輸入基線

flagship，AMD Ryzen AI MAX+ 395，16 個實體核心、32 個硬體執行緒、125 GiB RAM。Linux x86-64，rustc 1.99.1。每列是原版，預設 expanded，除非另外註明。暖編譯是 CLI 在同一程序反覆編譯的中位數，RSS 是另起一個程序編譯一次的峰值。CSS 位元組包含 CLI 尾端換行。

| 輸入 | 暖編譯 ms | 指令 M/compile | 峰值 RSS MiB | CSS bytes |
|---|---:|---:|---:|---:|
| Font Awesome | 13.25 | 281.52 | 21.65 | 104,579 |
| Bootstrap | 43.18 | 676.18 | 60.15 | 276,927 |
| Bulma | 120.54 | 1,886.91 | 229.41 | 763,799 |
| USWDS | 218.01 | 2,773.18 | 460.30 | 726,589 |
| `generated/large` | 6.08 | 94.59 | 20.80 | 521,029 |
| 同一輸入，compressed | 6.79 | 106.77 | 20.35 | 430,731 |
| `extend_heavy` | 3.07 | 48.14 | 17.61 | 13,530 |
| `extend_modules` | 2.34 | 43.70 | 15.52 | 6,623 |
| `user_functions` | 1.28 | 21.02 | 9.88 | 44,528 |
| `module_calls` | 1.55 | 25.09 | 9.75 | 106,334 |
| `use_graph` | 0.94 | 10.69 | 9.60 | 19,470 |

### 各階段的時間與 arena 用量

每格為「該階段毫秒 / 階段結束時 arena 游標 MiB」。獨立的探針版在同一程序暖機後量 10 次。最後一欄在結果複製出 arena 之前取樣；編譯器解構、結果複製、CLI 報告與啟動時間都在表外。入口解析欄只包含 entry 本身及其驗證。

| 輸入 | 入口解析 | 執行語句及載入模組 | 套用 extend、整理 import 與診斷結尾 | 輸出 CSS |
|---|---:|---:|---:|---:|
| `large` | 0.17 / 0.68 | 5.49 / 12.99 | 0.06 / 12.99 | 0.26 / 13.49 |
| `extend_heavy` | 0.14 / 0.68 | 0.12 / 1.17 | 2.82 / 11.45 | 0.05 / 11.51 |
| `extend_modules` | 0.02 / 0.03 | 0.45 / 1.42 | 1.92 / 8.39 | 0.04 / 8.43 |
| Bootstrap | 0.03 / 0.07 | 37.06 / 35.06 | 5.82 / 52.13 | 0.89 / 53.41 |
| Bulma | 0.02 / <0.01 | 112.99 / 199.30 | 6.03 / 219.21 | 1.18 / 221.84 |
| USWDS | 0.03 / <0.01 | 171.40 / 264.67 | 42.71 / 449.12 | 2.86 / 451.65 |

Bulma 的 221.84 MiB 中，199.30 MiB 在第一條 CSS 開始序列化之前、進入擴展階段時就已經消耗。USWDS 則在擴展與 import 整理階段再增加 **184.45 MiB**。單看輸出大小或只跑 `large.scss`，兩者都無法解釋。CPU 取樣也指向不同路徑。Bootstrap 有 21.5% 的使用者態 cycles 樣本落在 `eval_expr_inner` 本身，Bulma 為 15.4%，USWDS 只有 5.4%。這些是獨立符號版的 self samples，適合定位，不能當成某個改動能省下的百分比。

## 可實作的改善

### 1. 消除大型字串 map 建構時的重複搜尋

`Expr::Map` 對每個 key 先用 `Map::get` 查重，再用會重新查找 key 的 `Map::insert` 加入。對 n 個互異 key，兩次順序搜尋合計 n(n−1) 次相等比較。Font Awesome 的圖示表正好會走這條路，48.4% 的 cycles self samples 落在 `Value::sass_eq`。[map literal 求值](../core/src/eval/expr.rs) · [map 儲存與 Sass 相等規則](../core/src/value.rs)

實驗版保留輸入順序、預留向量容量、查重後直接 push。字串 key 在至少 32 項的 literal 用暫時的文字集合查重；引號不參與 Sass 字串相等判斷，其他型別仍走 `sass_eq`。集合只在建構期間使用，map 的公開行為與後續 lookup 路徑沿用現行設計。32 是實驗門檻。

- **真實專案。** Font Awesome 的時間降 67.1%，指令降 76.1%，RSS 約 22 MiB。Bootstrap、Bulma、USWDS 的指令變化各不到 1%，`large` 約持平。
- **大小曲線。** M2 Max 測 128、512、2,048 個互異字串 key，原版為 0.133、2.004、21.579 ms，原型為 0.047、0.183、0.750 ms。三種大小均輸出 35 bytes。這組固定輸出把成長成本定位到 map 建構。
- **落地驗收。** 加入大字串 map 的 CodSpeed case，另留小 map 與混合 key 控制組。發布前核對重複 key 的錯誤位置、帶單位數字、空 list/map 相等、求值與警告順序。原型已比對下述完整 sass-spec；永久 lookup index 的建構、更新與記憶體成本應另行計量。

### 2. 用 PGO 改善通用的 release binary

Linux 的 profile 來自 `large`（兩種 style）、`extend_heavy`、`extend_modules`、`module_calls`、`user_functions`、`use_graph`。四個真實框架全部留作測試。兩個 Linux 版本使用相同 rustc、release 設定及明定的 `x86_64-unknown-linux-gnu` target。以下為四輪交錯量測的中位數。

| 未參與訓練的專案 | 一般版 ms | PGO ms | 時間變化 | 指令 M，原版 → PGO |
|---|---:|---:|---:|---:|
| Font Awesome | 13.22 | 10.71 | −19.0% | 281.5 → 254.2 |
| Bootstrap | 43.42 | 36.46 | −16.0% | 676.2 → 573.5 |
| Bulma | 121.58 | 106.29 | −12.6% | 1,886.9 → 1,599.1 |
| USWDS | 219.31 | 202.07 | −7.9% | 2,773.2 → 2,518.7 |

M2 Max 以相同訓練權重重新產生 arm64 profile，再對同一組留出的 Bootstrap 和 Bulma 做交錯測試。每臂四次、每次 12 圈的暖編譯中位數分別為 **55.43 → 49.34 ms（−11.0%）** 與 **144.94 → 123.18 ms（−15.0%）**。兩種 style 的 CSS 和 stderr 逐位元相同。這是另一種架構上的獨立訓練。

Linux 訓練內的 `large` 為 6.04 → 4.58 ms（−24.2%）。stripped Linux CLI 從 3,360,616 增到 3,969,368 bytes（+18.1%）。PGO 值得做 release 工程實驗，需決定訓練集版本、profile 的產生或保存方式、產物大小預算，並用實際出貨的各 target 量測。四個框架上的 CSS 和 stderr 在兩種 style 均逐位元相同。此表與其他原型都是獨立 A/B，合併後須重新訓練與量測。

### 3. 在模組作用域內重用排序後的 extension store

現行 `ExtendPlan` 已按 scope 建構，但同一 scope 的規則在特定 foreign-extension 分支仍逐條排序、深複製同一份資料。實驗版用 `OnceCell` 延遲建構一次，沿用現有排序、每條規則自己的滿足條件快照與工作預算。[ExtendPlan 與 foreign store](../core/src/selector/mod.rs)

Linux `extend_modules` 由 **2.337 → 1.821 ms（−22.1%）**，43.70M → 33.02M 指令，RSS 15.66 → 13.36 MiB。M2 Max 用相同游標探針做 A/B，時間降 16.6%，最終游標減少 12.2%。在 Bootstrap、Bulma、USWDS，此改動的 Linux 指令差異各不到 0.3%。這項改善有明確的 gate 收益，USWDS 的 184 MiB 仍須獨立歸因。

## 記憶體與多入口吞吐量

### 原生 arena 容量的速度取捨

診斷版本只把 native arena 容量由 2 GiB 改為 32 MiB，超額請求沿用現有的系統配置器。下表是同一窗口交錯量測。32 MiB 限制單一 arena 的容量，程序仍可能使用更多記憶體。

| 輸入 | 單次 RSS MiB，原版 → 32 MiB | 暖編譯 ms，原版 → 32 MiB | 時間變化 |
|---|---:|---:|---:|
| `large` | 20.79 → 20.77 | 6.05 → 6.08 | +0.5% |
| Bootstrap | 60.30 → 40.04 | 43.32 → 44.81 | +3.5% |
| Bulma | 229.47 → 53.53 | 120.75 → 131.03 | +8.5% |
| USWDS | 460.12 → 85.41 | 220.16 → 272.98 | +24.0% |

USWDS 的 RSS 少 81.4%，代價是每次暖編譯多 53 ms；包含程序啟動的七輪交錯量測也得到 223.46 → 275.02 ms（檔案系統快取已暖）。因此容量適合作為有記憶體限制的部署選項來評估。追求一般使用者的預設速度，優先減少求值與擴展時實際建立的暫存資料。

### `-j` 的實測工作量

同一組 10 個 `bench/corpus/modular/entry_*.scss`，使用其 vendor load path、一般 CLI、無 source map、丟棄 CSS。每個程序可用 16 個實體核心，各取 7 次中位數，含程序啟動與檔案讀取。

| workers | 批次時間 ms | 峰值 RSS MiB |
|---:|---:|---:|
| 1 | 25.55 | 13.33 |
| 2 | 15.40 | 21.51 |
| 4 | 10.26 | 35.75 |
| 8 | 8.37 | 61.84 |
| 10 | 6.89 | 74.00 |

這批工作從 1 到 10 個 workers 得到 3.71 倍吞吐量，峰值增加 5.55 倍。記憶體預算接近 40 MiB 時，這組 entry 以 `-j 4` 完成約 10 ms；含 USWDS 的批次需要按自己的峰值重測。

### `list.append` 的二次方記憶體成長

反覆執行 `$l: list.append($l, $i)`，只在結尾輸出長度。每次新建一份 `Rc<[Value]>`，舊 buffer 在 arena 中留到編譯結束。M2 Max 測 250、500、1,000、1,500 次 append，最終游標分別為 1.96、7.73、30.71、68.95 MiB，CSS 僅 16–17 bytes。將長度至少 64 的新 buffer 改在系統配置器上建構，1,500 次的 RSS 從 72.05 降到 4.39 MiB。元素複製的 CPU 成本仍隨長度平方成長，64 的門檻、其他有生存期重疊的列表以及 Wasm 成本尚待驗證；目前證據限於合成輸入。[list.append](../core/src/builtins/list.rs)

### Source map 的中間資料

`SmCollector::finalize` 已把 mapping 依產生位置排序並依序走訪。現行實作先按行存入 `Vec<Vec<Segment>>`，接著再走一次以產生 VLQ。expanded `large.scss` 有 20,800 個 segment，分布在 19,200 個非空 mapping 行。實驗版保留排序、UTF-16 欄位與 source id 初次出現順序，在同一輪直接寫 VLQ。M2 Max 透過 library API 編譯並序列化 map JSON，四次取中位數，峰值 RSS 從 **23.14 → 20.61 MiB**；compressed 則是 20.85 → 20.55 MiB。四個輸入在兩種 style 的 CSS 與 map JSON 均與原版相同，包含非 ASCII 與非 BMP 字元。不同語料的時間變化方向不一致，目前把它列為 expanded source map 的記憶體改善。[source map 產生器](../core/src/sourcemap.rs)

## 量測方式與重現

- **硬體與版本。** Linux 單入口 A/B 綁在 logical CPU 4，stock 與候選使用同一份 commit 和 lockfile。release 使用 thin LTO、單一 codegen unit、panic abort，沿用發行的 CPU 相容設定。實際框架版本分別是 Font Awesome `70fb2dd`、Bootstrap `d35950e`、Bulma `741da22`、USWDS `95717ff`，使用 manifest 的 entry 和 load path。[固定版本與入口](real-world/projects.json)
- **每次編譯。** `--loop` 先做一次暖機，entry 原始碼只讀一次，計時圈共用 importer、使用 silent warning handler，編譯器仍執行正常有 URL 的診斷路徑。程序層的 `perf stat` 計數含啟動與暖機，故用 `(高次數計數 − 低次數計數) / 次數差` 得到每次 user-mode 指令與 cycles。map 原型用三輪交錯 A/B，框架取 2/7 次，gate 取 8/24 次；其他 Linux 原型用四輪、2/8 或 8/32 次。表中的暖編譯 ms 取各輪高次數的 CLI 內部時間中位數。接近 1% 的 wall 變化只供參考。
- **記憶體與剖析。** Linux RSS 由小型 C 程序 fork/exec 並以 `wait4` 讀取子程序峰值；MiB = KiB / 1024。階段探針只讀取 arena 游標與時鐘。CPU 熱點另用同一原始碼、保留符號的 release 版，以 `perf record -e cycles:u -F 1997` 取樣。這些數據分別回答程序峰值、arena 用量歸屬與 CPU 時間歸屬。
- **正確性範圍。** stock、map 與跨模組 extend 原型各跑完整 pinned sass-spec 兩種 style。三者 expanded 都是 14,114/14,258；compressed 都是 14,052/14,258（使用 `COMPRESSED_EXPECT.txt`）。`regress.py` 逐案例比較，兩個原型、兩種 style 均 0 gained、0 regressed。錯誤案例在這個指標檢查是否正確拒絕，完整 stderr 仍須另做 live parity。Linux 各 A/B 的受測 corpus 另行檢查成功結束、stdout 與 stderr 逐位元一致。這次量測聚焦 native CLI 與列出的 library API，npm、Wasm、watch 的使用成本需要分開量。
- **既有工作的界線。** 九月報告的 deprecation、selector 和配置次數已有多輪修正。這裡以 0.22.2 的兩臂比較評估收益。另試過在沒有外部 extension 可見時跳過模組排序，USWDS 僅少 0.17% 指令，約 460 MiB 的峰值不動，可以降低這個方向的優先度。[先前評估與已落地項目](../docs/PERF_PLAN_2026-09-16.md)

以下命令可在獨立 checkout 重現 flagship 基線，CPU 編號可依機器調整。

```sh
cargo build --release --locked --bin sasso
node bench/real-world/run.mjs setup --only=font-awesome,bootstrap,bulma,uswds
entry=bench/real-world/repos/font-awesome/scss/fontawesome.scss
for n in 2 7; do
  taskset -c 4 perf stat -e instructions:u,cycles:u -- \
    target/release/sasso --no-source-map --no-css --loop "$n" "$entry"
done
```

重現 PGO 的順序是以指定 target 建 release 控制組，再以 `-Cprofile-generate=<絕對目錄>` 建訓練版。對七個訓練 workload 各執行 `--loop 8`（compressed large 為 4）。用同 LLVM 主版本的 `llvm-profdata merge` 合併資料，再用 `-Cprofile-use=<絕對路徑>` 及另一個 target-dir 重建。每次只改一個因素，最後用原本留出的框架重跑兩臂。若採用 map 最佳化，應從有該變更的 commit 重訓。

就開發次序而言，先把大 map case 加進 CodSpeed 並落地建構修正；發行流程可平行驗證 PGO。對低記憶體使用情境，以單入口 USWDS 峰值和多入口每批時間做雙指標，優先追查擴展的 184 MiB，以及 Bulma 求值的 199 MiB。這兩個指標能區分真正減少暫存資料的改動，以及單純把工作轉移到系統配置器的改動。

## 大型 map 修正與 PGO 合併量測

2026-12-10，`e46b338` 將大型 map literal 修正、離線測試和 CodSpeed case 納入分支。flagship 重新比較三個 release CLI，並用修正後的程式碼重新訓練 PGO。訓練仍採前述七個 workload 與相同權重。四個真實框架及新 map gate 均未參與訓練。三個版本輪替六種執行次序，每臂六個樣本，下表為暖編譯中位數。

| 輸入 | 0.22.2 ms | map 修正 ms | map 修正 + PGO ms |
|---|---:|---:|---:|
| 新的 2,048 鍵 map gate | 10.126 | 0.655 | 0.498 |
| Font Awesome | 13.204 | 4.329 | 3.438 |
| Bootstrap | 43.200 | 42.956 | 36.248 |
| Bulma | 120.721 | 123.316 | 106.382 |
| USWDS | 225.999 | 223.887 | 208.516 |
| `large` | 6.215 | 6.204 | 4.790 |
| `module_calls` | 1.568 | 1.535 | 1.321 |

Font Awesome 單靠 map 修正少做 76.1% 指令（281.52M → 67.22M），重訓 PGO 後降到 56.81M。以修正版為起點，PGO 在四個框架另省 6.9–20.6% 暖編譯時間。Linux CLI 因 PGO 由 3,365,344 增至 3,964,032 bytes（+17.8%）。目前 PGO 仍為獨立的發行實驗。

Bulma 第一輪 map 修正版慢 2.2%，指令則少 0.6%。為檢查這項差異，用同一原始碼目錄、同一個 target triple 與相同 release 設定重建原版和修正版，再做六輪交錯量測。Bulma 為 **120.460 → 120.308 ms**，Font Awesome 為 **13.045 → 4.283 ms**。另試把建構 map 的程式獨立成函式，Bulma 得到 120.938 ms。Bulma 的時間差異沒有穩定方向，分支保留直接在求值分支內處理的版本。

記憶體另以各六個獨立程序量峰值 RSS。原版 → map 修正版，2,048 鍵 gate 為 9.31 → 9.31 MiB、Font Awesome 21.63 → 21.67 MiB、Bulma 227.88 → 216.07 MiB、USWDS 460.97 → 458.90 MiB。Font Awesome 的加速幾乎沒有改變程序峰值。USWDS 仍有接近 460 MiB 的記憶體熱點。

32 個鍵的門檻也單獨驗證過。M2 Max 上，控制組與索引組均使用預配置的向量、單次查重，在同一個 release binary 切換是否啟用索引。32 個互異字串鍵時，12 組交錯測試各執行 15,000 次編譯，15.85 → 13.83 µs，12 組都較快。8 個鍵的另一組 sweep 未量到穩定收益。

### 相容性與涵蓋範圍

- 修正版與 stock 在 **28,516 次 sass-spec 編譯**的原始 stdout、stderr 及退出狀態逐一相同。另自乾淨的 `e46b338` 重建後重跑，以及用重訓 PGO 版本分別跑同一套比對，兩者仍為零差異。兩種 style 各 14,258 案，包含預期失敗的案例。expanded、compressed 的既有通過數分別維持 14,114、14,052。
- 對 pinned dart-sass 1.104.1 另跑 502 個 live parity 測試，全數通過。新增離線測試覆蓋字串引號與插值、單位換算、巢狀 map key、插入順序與錯誤優先順序。新 gate 在 expanded / compressed 均與 dart-sass 逐位元相同。[離線 regression](../tests/integration.rs) · [gate 產生器](scripts/gen_gate_corpora.py)
- 表中七個 workload 另比較三版本在兩種 style、無 map 與內嵌 map 並帶來源內容時的 stdout、stderr 及成功狀態，全部相同。
- 本機 release benchmark 可執行新增的 `large_map_literal_with_url_silent`。另用 debug 跑 benchmark 時，舊版的 selector preflight 已會卡住，變更版在該處收到 SIGSEGV。上表一律量 release。遠端 PR 的 CodSpeed gate 仍需在發布分支後執行。
