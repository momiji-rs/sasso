# 大量產生無區塊的 `@layer` 時，配置器如何影響編譯成本

2026-12-15 在 macOS arm64 比較 [PR #331](https://github.com/momiji-rs/sasso/pull/331)
的基準版 `98836c2` 和候選版 `74508b8`。同一個迴圈產生 16,000 條規則時，使用 Rust
預設配置器的編譯時間增加 29.1%，峰值 RSS 增加 17.3%。使用 CLI 同款 `ScopedAlloc`
時，編譯時間變化不到 2%，峰值 RSS 增加 9.4%。

## 重現輸入

```scss
@for $i from 1 through 16000 { @layer item-#{$i}; }
```

把迴圈上限替換為下表的規則數。四種規模的 expanded CSS 都以 CLI 的
`-q --no-source-map` 比對，兩版輸出與 dart-sass 1.104.1 逐位元組一致。

這個合成案例只解析一次 `@layer`，求值時每次迭代都要產生一個輸出節點。
PR 將 `OutNode` 從 104 B 縮至 88 B，但
[`childless_at_rule`](../core/src/eval/mod.rs) 仍會為每條規則配置一個
`Box<OutAtRule>`，其中包含空的 body。這種輸入放大了額外配置的成本，
也限制了精簡 AST 所能節省的空間。這次量測涵蓋整個 PR，未單獨隔離 boxing 的影響。

## 同機實測

每格列出基準版 → 候選版。時間為每次暖編譯的毫秒數，峰值 RSS 為每個程序的 MiB。

| 規則數 | ScopedAlloc 時間 | ScopedAlloc 峰值 RSS | 預設配置器時間 | 預設配置器峰值 RSS |
|---:|---:|---:|---:|---:|
| 1,024 | 0.120 → 0.121 | 2.88 → 3.05 | 0.164 → 0.233 (+42.2%) | 3.44 → 3.64 |
| 4,096 | 0.485 → 0.492 | 4.11 → 4.45 | 0.642 → 0.907 (+41.3%) | 4.22 → 4.62 |
| 16,000 | 2.297 → 2.270 | 8.90 → 9.73 | 2.486 → 3.211 (+29.1%) | 7.61 → 8.92 |
| 32,000 | 3.821 → 3.904 | 15.00 → 16.80 | 4.926 → 6.376 (+29.4%) | 10.98 → 13.47 |

## 量測方式

1. 使用 rustc 1.99.1 分別執行 `cargo build --release`。每版各建兩個 Rust
   測試程式，使用 `-O -C lto=thin -C codegen-units=1 -C panic=abort`。
   其中一個設定 `#[global_allocator] static GLOBAL: sasso::ScopedAlloc = sasso::ScopedAlloc;`，
   另一個使用預設配置器。
2. 在計時前讀取檔案，設定 `Options::default().with_url(path)` 並安裝空的
   `with_warn_handler`。先呼叫一次 `sasso::compile` 暖機，再用 `Instant` 計時。
   依表格順序，每個程序分別編譯 400、110、30、14 次。每次將 CSS 傳給
   `std::hint::black_box`，檢查長度與暖機相同後釋放。
3. 每種規模和配置器交錯執行四輪 ABBA，每次啟動新程序。A 為基準版，B 為候選版。
   每版各取八個程序的平均單次編譯時間中位數，以及 `os.wait4` 回報的
   `ru_maxrss` 中位數。macOS 的 RSS 以位元組計，除以 1,048,576 換算為 MiB。

後續可測試讓無區塊的 at-rule 直接保存名稱、前置文字與來源位置，確認
`OutNode` 仍在 88 B 以內，再以兩種配置器重跑本案例和一般樣式表。
